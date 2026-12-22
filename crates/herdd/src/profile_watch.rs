//! The profile watcher: scans, acknowledgements, the acknowledged profile, the
//! herdr target with the I14 instance lock, the web port and the artifacts origin.

use std::sync::Arc;
use std::time::Duration;

use herd_profile::ack::{self, ChangeClass, FileState};
use herd_profile::files;
use herd_profile::ActiveProfile;
use herd_protocol::kinds::{Ack, AckFile};
use herd_protocol::types::PendingAck;
use herd_protocol::{CommandKind, CommandStatus, EventKind};
use herd_store::model::{CommandFilter, Decided, EventDraft, NewCommand, Origin};
use serde_json::json;

use crate::state::{lock, Shared};
use crate::sys::{self, LockFile};
use crate::HerdrTarget;

/// Open `ack` commands: (id, files they list).
async fn open_acks(shared: &Shared) -> Vec<(String, Vec<AckFile>)> {
    let rows = shared
        .store
        .read(|v| {
            v.commands(&CommandFilter {
                statuses: vec![CommandStatus::Suggested],
                ..CommandFilter::default()
            })
        })
        .await
        .unwrap_or_default();
    rows.into_iter()
        .filter(|c| c.kind == CommandKind::Ack.as_str())
        .filter_map(|c| {
            let files = match c.params.to_value() {
                serde_json::Value::Object(m) => Ack::from_map(m).ok()?.files,
                _ => return None,
            };
            Some((c.id, files))
        })
        .collect()
}

async fn file_ack(shared: &Shared, files: Vec<AckFile>) -> Option<String> {
    let id = shared.new_command_id();
    let a = Ack { files };
    let params = serde_json::Value::Object(a.to_map());
    let listed: Vec<String> = a.files.iter().map(|f| f.file.clone()).collect();
    let cid = id.clone();
    let r = shared
        .store
        .write(Origin::herdd(), move |tx| {
            let _ = tx.submit_command(
                NewCommand::new(cid, CommandKind::Ack, Decided::Suggested)
                    .params(params)
                    .reason("profile files wait for the owner's acknowledgement"),
            )?;
            tx.append_event(
                EventDraft::new(EventKind::NoticeRaised)
                    .field("kind", "ack")
                    .field(
                        "text",
                        format!(
                            "profile files wait for acknowledgement: {}",
                            listed.join(", ")
                        ),
                    ),
            )?;
            Ok::<(), herd_store::Error>(())
        })
        .await;
    r.ok().map(|_| id)
}

/// One scan. `first`: at start, also appends `config.loaded`.
pub(crate) async fn scan(shared: &Arc<Shared>, first: bool) {
    let _held = shared.profile_lock.lock().await;
    let home = shared.home.clone();
    let states: Vec<FileState> = match tokio::task::spawn_blocking(move || ack::scan(&home)).await {
        Ok(Ok(s)) => s,
        _ => {
            shared
                .notice_once(
                    "scan",
                    "profile",
                    "the profile directory cannot be read".into(),
                )
                .await;
            return;
        }
    };
    // A file with an error is never installed. Say so once for each copy of it, so a bad
    // edit is not ignored without a word.
    for s in &states {
        let (Some(h), Some(e)) = (&s.live_hash, s.errors.first()) else {
            continue;
        };
        let at = match (e.line, &e.key) {
            (Some(l), _) => format!(" on line {l}"),
            (None, Some(k)) => format!(" at {k}"),
            (None, None) => String::new(),
        };
        let hint = e
            .suggestion
            .as_ref()
            .map(|x| format!(" (did you mean {x}?)"))
            .unwrap_or_default();
        let keep = if s.acked_hash.is_some() {
            "herd keeps using the last copy that loaded"
        } else {
            "herd does not use it until it is fixed"
        };
        shared
            .notice_once(
                &format!("profile_error:{}:{h}", s.rel),
                "profile",
                format!("{} has an error{at}: {}{hint}. {keep}.", s.rel, e.message),
            )
            .await;
    }
    // A table herd no longer has and ignores (`[phone]`): one notice per start of herdd,
    // until the owner deletes it.
    for s in &states {
        for w in &s.warnings {
            shared
                .notice_once(
                    &format!(
                        "profile_warning:{}:{}",
                        s.rel,
                        w.key.as_deref().unwrap_or("")
                    ),
                    "profile",
                    format!("{}: {}", s.rel, w.message),
                )
                .await;
        }
    }
    let active = shared.profile();
    // Free and tightening changes of an acknowledged profile apply at once. Each is
    // recorded as `ack:<file>` with its own `policy.tightened` event (actor herdd), so the
    // acknowledgement check of profile.md section 9 can follow it, but only when the copy
    // it replaces is the one the store records: a change on top of a copy someone wrote
    // into state/acked/ directly must not vouch for that copy. The one removal that
    // tightens (an override that set only `[probe].newer`) is installed as `absent`.
    let mut installed = false;
    if active.acked {
        for s in &states {
            if matches!(s.class, ChangeClass::Free | ChangeClass::Tighten)
                && s.errors.is_empty()
                && install_recorded(shared, s, &s.ack_hash()).await
            {
                installed = true;
            }
        }
    }
    if installed {
        reload(shared).await;
    }
    let guarded: Vec<&FileState> = states
        .iter()
        .filter(|s| s.class == ChangeClass::Guarded && s.live_hash.is_some() && s.errors.is_empty())
        .collect();
    let mut open = open_acks(shared).await;
    {
        // The guarded changes
        // that wait at the same time share one `ack`, so one approve installs them all, each
        // file still listed with its own hash (and shown with its own diff). Before the first
        // acknowledgement that is every profile file. When a file is new to the wait, or
        // changed again after its ack was filed, every open ack is withdrawn so it cannot be
        // approved, and one ack listing every waiting file with its current hash replaces
        // them (profile.md section 4 step 3). This holds before the first acknowledgement
        // too: a profile edited after the first ack was filed, before the owner approved it,
        // used to leave that ack listing the old copy, and the board kept Approve locked.
        // Approval still installs only a file whose live hash is the listed one, so an unseen
        // copy is never installed.
        let all_listed = guarded.iter().all(|s| {
            open.iter().any(|(_, fs)| {
                fs.iter()
                    .any(|f| f.file == s.rel && f.content_hash == s.ack_hash())
            })
        });
        if !all_listed {
            for (id, _) in &open {
                let cid = id.clone();
                let _ = shared
                    .store
                    .write(Origin::herdd(), move |tx| tx.dismiss_command(&cid))
                    .await;
            }
            open.clear();
            let files: Vec<AckFile> = guarded
                .iter()
                .map(|s| AckFile {
                    file: s.rel.clone(),
                    content_hash: s.ack_hash(),
                })
                .collect();
            if let Some(id) = file_ack(shared, files.clone()).await {
                open.push((id, files));
            }
        }
    }
    let pending: Vec<PendingAck> = guarded
        .iter()
        .map(|s| PendingAck {
            file: s.rel.clone(),
            content_hash: s.ack_hash(),
            command: open
                .iter()
                .find(|(_, fs)| fs.iter().any(|f| f.file == s.rel))
                .map(|(id, _)| id.clone()),
        })
        .collect();
    *lock(&shared.pending) = pending.clone();
    if first {
        let errors: Vec<serde_json::Value> = states
            .iter()
            .flat_map(|s| {
                s.errors.iter().map(|e| {
                    json!({"file": e.file, "key": e.key, "message": e.message, "suggestion": e.suggestion})
                })
            })
            .collect();
        let ok = errors.is_empty();
        let pend: Vec<String> = pending.iter().map(|p| p.file.clone()).collect();
        let acked = active.acked;
        let _ = shared
            .store
            .write(Origin::herdd(), move |tx| {
                tx.append_event(
                    EventDraft::new(EventKind::ConfigLoaded)
                        .field("ok", ok)
                        .field("acknowledged", acked)
                        .field("errors", errors)
                        .field("pending", pend),
                )
                .map(drop)
            })
            .await;
    }
}

/// Installs one free or tightening change: staged, recorded (when the replaced copy is the
/// recorded one), then put in place. True when it was installed.
async fn install_recorded(shared: &Shared, s: &FileState, hash: &str) -> bool {
    let Ok(staged) = ack::stage_acked(&shared.home, &s.rel, hash) else {
        return false;
    };
    record_install(shared, &s.rel, hash, s.acked_hash.clone(), s.class, staged).await
}

/// Records a staged free or tightening copy of `rel` with content `hash` as herdd's own
/// install over the acknowledged copy `replaced` (only when that is the copy the store
/// records), then puts it in place. The caller holds the profile lock. True when it is in
/// place.
pub(crate) async fn record_install(
    shared: &Shared,
    rel: &str,
    hash: &str,
    replaced: Option<String>,
    class: ChangeClass,
    staged: ack::Staged,
) -> bool {
    let (rel, h) = (rel.to_string(), hash.to_string());
    let class = if class == ChangeClass::Free {
        "free"
    } else {
        "tighten"
    };
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            let key = format!("ack:{rel}");
            let recorded = tx.policy(&key)?.map(|p| p.value);
            if recorded.is_some() && recorded == replaced {
                tx.set_policy(
                    &key,
                    &h,
                    EventDraft::new(EventKind::PolicyTightened)
                        .field("what", "ack")
                        .field(
                            "detail",
                            json!({"file": rel, "content_hash": h, "class": class,
                                   "replaces": replaced}),
                        ),
                )?;
            }
            Ok::<(), herd_store::Error>(())
        })
        .await;
    staged.commit().is_ok()
}

/// profile.md section 9: does the acknowledgement of the loaded `policy.toml` point at an
/// event that vouches for this content? Either the owner on the web acknowledged it
/// (`policy.loosened`), or herdd installed a free or tightening change over the recorded
/// copy (`policy.tightened`, actor herdd); in both the event's hash is the content's.
fn policy_ack(view: &herd_store::View<'_>, hash: &str) -> Result<(), String> {
    acked_by_owner(view, "policy.toml", hash)
}

/// The same check for any acknowledged file (`rules.toml` before a rule fires, I6).
fn acked_by_owner(view: &herd_store::View<'_>, file: &str, hash: &str) -> Result<(), String> {
    let row = view
        .policy(&format!("ack:{file}"))
        .map_err(|e| e.to_string())?
        .ok_or("no acknowledgement of it is recorded")?;
    if row.value != hash {
        return Err("the recorded acknowledgement is for other content".into());
    }
    let e = view
        .event_at(row.cause_seq)
        .map_err(|e| e.to_string())?
        .ok_or("the event of its acknowledgement is not kept")?;
    let payload = e.payload.to_value();
    if payload["detail"]["content_hash"].as_str() != Some(hash) {
        return Err("the event of its acknowledgement names other content".into());
    }
    let owner = e.kind == EventKind::PolicyLoosened.as_str()
        && e.actor_kind == "owner"
        && e.channel == "web";
    let install = e.kind == EventKind::PolicyTightened.as_str()
        && e.actor_kind == "herdd"
        && e.channel == "internal";
    if owner || install {
        Ok(())
    } else {
        Err(format!(
            "its acknowledgement was made by {} on {}, not the owner on the web",
            e.actor_kind, e.channel
        ))
    }
}

/// Sets `rules_trusted`: no rule fires unless the acknowledgement of the loaded `rules.toml`
/// is the owner's on the web with this hash (I6, profile.md section 9). No `rules.toml`: no
/// rules, nothing to trust.
async fn with_rules_trust(shared: &Shared, mut a: ActiveProfile) -> ActiveProfile {
    let Some(hash) = a.rules_hash.clone().filter(|_| a.acked) else {
        a.rules_trusted = a.acked;
        return a;
    };
    let h = hash.clone();
    let checked = shared
        .store
        .read(move |v| Ok::<_, herd_store::Error>(acked_by_owner(v, "rules.toml", &h)))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    a.rules_trusted = checked.is_ok();
    let has_rules = a
        .rules
        .as_ref()
        .is_some_and(|r| !r.rule.is_empty() || r.judge.is_some() || r.supervisor.is_some());
    if let (Err(why), true) = (checked, has_rules) {
        shared
            .notice_once(
                &format!("untrusted_rules:{hash}"),
                "profile",
                format!(
                    "the acknowledged rules.toml is not one the owner acknowledged on the web \
                     ({why}): no rule fires and no judge or supervisor runs until the owner \
                     acknowledges it"
                ),
            )
            .await;
    }
    a
}

/// Sets `policy_trusted` on a loaded profile; raises one notice per untrusted content.
async fn with_trust(shared: &Shared, a: ActiveProfile) -> ActiveProfile {
    let mut a = with_rules_trust(shared, a).await;
    let Some(hash) = a.policy_hash.clone().filter(|_| a.acked) else {
        a.policy_trusted = true;
        return a;
    };
    let h = hash.clone();
    let checked = shared
        .store
        .read(move |v| Ok::<_, herd_store::Error>(policy_ack(v, &h)))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    a.policy_trusted = checked.is_ok();
    if let Err(why) = checked {
        shared
            .notice_once(
                &format!("untrusted_ack:{hash}"),
                "profile",
                format!(
                    "the acknowledged policy.toml is not one the owner acknowledged on the web \
                     ({why}): its levels apply, but no act runs at auto until the owner \
                     acknowledges it"
                ),
            )
            .await;
    }
    a
}

/// At start: the acknowledgement check of the profile herdd started with.
pub(crate) async fn check_trust(shared: &Arc<Shared>) {
    let current = (*shared.profile()).clone();
    if current.acked {
        let checked = with_trust(shared, current).await;
        shared.profile_tx.send_replace(Arc::new(checked));
        clamp_grants(shared).await;
    }
}

/// Clamps the live grants to the acknowledged `policy.toml`. An away grant is held to
/// `[away]`: a kind it no longer allows is dropped, and no grant lasts longer than `max_hours`
/// from its creation. A switch (a lane grant) is held to its lane the same way: a kind the
/// lane's table for its light no longer holds is dropped, it lasts at most the lane's
/// `max_hours`, and it ends when the lane is gone. A grant with no kind left ends
/// (`grant.ended`, `why: "clamped"`); a narrowed one appends `policy.tightened`; either
/// raises one notice.
pub(crate) async fn clamp_grants(shared: &Arc<Shared>) {
    let p = shared.profile();
    let Some(policy) = p.policy.as_ref().filter(|_| p.acked).cloned() else {
        return;
    };
    let away = policy.away.clone();
    let now = shared.now();
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            let mut changed = Vec::new();
            let mut switched = Vec::new();
            for g in tx.live_grants(now)? {
                let kinds: Vec<CommandKind> = g
                    .kinds
                    .to_value()
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|k| k.as_str().and_then(|k| CommandKind::parse(k).ok()))
                            .collect()
                    })
                    .unwrap_or_default();
                let is_switch = g.origin == herd_protocol::GrantOrigin::Lane.as_str();
                // What the acknowledged policy still lets this grant raise, and for how long.
                let (keep, max_hours): (Vec<CommandKind>, u32) = if is_switch {
                    let lane = g.lane.as_deref().and_then(|name| policy.lane_named(name));
                    let light = g
                        .light
                        .as_deref()
                        .and_then(|l| herd_protocol::Light::parse(l).ok());
                    match (lane, light) {
                        (Some(lane), Some(light)) => (
                            kinds
                                .iter()
                                .copied()
                                .filter(|k| lane.table(light).contains_key(k))
                                .collect(),
                            lane.max_hours,
                        ),
                        // The lane is gone: nothing bounds the switch, so it ends.
                        _ => (Vec::new(), 0),
                    }
                } else if g.origin == herd_protocol::GrantOrigin::Away.as_str() {
                    (
                        kinds
                            .iter()
                            .copied()
                            .filter(|k| away.kinds.contains(k) || away.new_work.contains(k))
                            .collect(),
                        away.max_hours,
                    )
                } else {
                    continue;
                };
                // The minute of slack grant.create allows.
                let max = i64::from(max_hours) * 3_600_000;
                let ends = g.expires_at.min(g.created_at + max + 60_000);
                if keep.len() == kinds.len() && ends == g.expires_at {
                    continue;
                }
                if tx.clamp_grant(&g.id, &keep, ends)? {
                    if is_switch {
                        switched.push(format!(
                            "{} ({})",
                            g.id,
                            g.lane.as_deref().unwrap_or("no lane")
                        ));
                    } else {
                        changed.push(g.id);
                    }
                }
            }
            if !changed.is_empty() {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "grant")
                        .field(
                            "text",
                            format!(
                                "the acknowledged policy.toml [away] is tighter now: grants {} \
                                 were narrowed or ended to fit it",
                                changed.join(", ")
                            ),
                        ),
                )?;
            }
            if !switched.is_empty() {
                tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "grant")
                        .field(
                            "text",
                            format!(
                                "the lanes of the acknowledged policy.toml are tighter now: \
                                 the switches {} were narrowed or ended to fit them",
                                switched.join(", ")
                            ),
                        ),
                )?;
            }
            Ok::<_, herd_store::Error>(())
        })
        .await;
}

/// Loads the acknowledged profile again and pushes it with the herdr target.
pub(crate) async fn reload(shared: &Arc<Shared>) {
    let home = shared.home.clone();
    match tokio::task::spawn_blocking(move || ActiveProfile::load_acked(&home)).await {
        Ok(Ok(a)) => {
            let a = with_trust(shared, a).await;
            shared.profile_tx.send_replace(Arc::new(a));
            clamp_grants(shared).await;
            push_target(shared);
            start_artifacts(shared);
        }
        Ok(Err(errors)) => {
            let first = errors
                .first()
                .map(|e| e.message.clone())
                .unwrap_or_default();
            // No acknowledged profile.toml yet is the normal state before the first ack.
            if !first.contains("no profile.toml") {
                shared
                    .notice(
                        Default::default(),
                        "profile",
                        format!("the acknowledged profile does not load: {first}"),
                    )
                    .await;
            }
        }
        Err(_) => {}
    }
}

/// Computes and pushes the herdr target.
pub(crate) fn push_target(shared: &Arc<Shared>) {
    let p = shared.profile();
    let target = (|| {
        if !p.acked {
            return None;
        }
        let pt = p.profile.as_ref()?;
        let socket = shared.herdr_override.clone().or_else(|| {
            (!pt.watch.herdr_socket.is_empty()).then(|| pt.watch.herdr_socket.clone().into())
        });
        let Some(socket) = socket else {
            let s = shared.clone();
            tokio::spawn(async move {
                s.notice_once(
                    "no_herdr_socket",
                    "herdr",
                    "no herdr socket: set [watch].herdr_socket or pass --herdr-socket".into(),
                )
                .await;
            });
            return None;
        };
        let poll = shared
            .timings
            .herdr_poll_override
            .unwrap_or(Duration::from_millis(pt.watch.herdr_poll_ms));
        let readonly = !instance_lock(shared, &socket);
        if readonly {
            let s = shared.clone();
            let text = format!(
                "another herd instance acts on the herdr session at {}: this one only reads",
                socket.display()
            );
            tokio::spawn(async move {
                s.notice_once("herdr_readonly", "herdr", text).await;
            });
        }
        Some(HerdrTarget {
            socket,
            poll,
            readonly,
        })
    })();
    shared.herdr_tx.send_if_modified(|cur| {
        if *cur != target {
            *cur = target;
            true
        } else {
            false
        }
    });
}

/// The I14 lock key of a herdr socket path: its directory resolved, then its file name.
/// This works before the socket exists, so a herdd started before herdr and one started
/// after it take the same key even when the path goes through a symlink (on macOS `/tmp`
/// is `/private/tmp`).
fn lock_key(socket: &std::path::Path) -> std::path::PathBuf {
    let dir = socket.parent().and_then(|d| std::fs::canonicalize(d).ok());
    match (dir, socket.file_name()) {
        (Some(d), Some(name)) => d.join(name),
        _ => socket.to_path_buf(),
    }
}

/// I14: the per-user lock keyed by the canonical herdr socket path. True when this
/// instance holds it. A changed key (the socket's directory resolves elsewhere now)
/// takes the new lock and releases the old one.
fn instance_lock(shared: &Shared, socket: &std::path::Path) -> bool {
    let key = lock_key(socket);
    let hash = ack::content_hash(key.to_string_lossy().as_bytes());
    let name = format!("herdr-{}.lock", &hash[7..23]);
    let path = shared.instance_lock_dir.join(name);
    let mut held = lock(&shared.instance_lock);
    if let Some((p, l)) = held.as_ref() {
        if p == &path {
            return l.is_some();
        }
    }
    if sys::mkdir_private(&shared.instance_lock_dir).is_err() {
        return false;
    }
    let l: Option<LockFile> = LockFile::try_take(&path).ok().flatten();
    let mine = l.is_some();
    if let Some((_, Some(old))) = held.take() {
        old.release();
    }
    *held = Some((path, l));
    mine
}

/// The web port: the acknowledged profile's, else the live profile's, else 4848 (one port
/// for the board and the pages).
pub(crate) fn web_port(shared: &Shared) -> u16 {
    let p = shared.profile();
    if let Some(pt) = &p.profile {
        return pt.web.port;
    }
    std::fs::read_to_string(shared.home.profile_dir().join("profile.toml"))
        .ok()
        .and_then(|t| files::parse_profile(&t).ok())
        .map(|pt| pt.web.port)
        .unwrap_or(herd_profile::files::DEFAULT_WEB_PORT)
}

/// The content host and the Library when the acknowledged profile names
/// `[paths].artifacts_config`; artifacts never reads the process environment. Pages are served
/// on herdd's own web port under the host name `localhost` (`library::Content`), so nothing
/// else binds a port. Returns whether the content host is up.
pub(crate) fn start_artifacts(shared: &Shared) -> bool {
    if lock(&shared.content).is_some() {
        return true;
    }
    let p = shared.profile();
    let Some(pt) = p.profile.as_ref() else {
        return false;
    };
    if pt.paths.artifacts_config.is_empty() {
        return false;
    }
    let mut env = artifacts::Env::default();
    env.set("ARTIFACTS_CONFIG", pt.paths.artifacts_config.clone());
    // `~` in the artifacts config is the owner's home, as for the `artifacts` command the
    // agents run; only HOME is passed, never an ARTIFACTS_* variable of herdd's environment.
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| h.starts_with('/'))
        .unwrap_or_else(|| shared.home.root().to_string_lossy().into_owned());
    env.set("HOME", home);
    let Ok(cfg) = artifacts::Config::load(&artifacts::LoadOptions {
        env: Some(env),
        port: None,
    }) else {
        return false;
    };
    let Ok(store) = artifacts::Store::open(&cfg) else {
        return false;
    };
    let port = shared.web_addr().port();
    let Some(content) = crate::library::Content::new(store, port) else {
        return false;
    };
    *lock(&shared.content) = Some(Arc::new(content));
    true
}

/// The scan loop.
pub(crate) async fn run(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(shared.timings.profile_scan).await;
        scan(&shared, false).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{lock_key, policy_ack};
    use herd_protocol::{Channel, EventKind};
    use herd_store::model::{EventDraft, Origin};
    use herd_store::{OpenOptions, Store};
    use serde_json::json;

    fn record(store: &Store, origin: Origin, kind: EventKind, hash: &str) {
        let h = hash.to_string();
        store
            .write(origin, move |tx| {
                tx.set_policy(
                    "ack:policy.toml",
                    &h,
                    EventDraft::new(kind)
                        .field("what", "ack")
                        .field("detail", json!({"file": "policy.toml", "content_hash": h})),
                )
                .map(drop)
            })
            .wait()
            .unwrap();
    }

    fn check(store: &Store, hash: &str) -> Result<(), String> {
        let h = hash.to_string();
        store
            .read(move |v| Ok::<_, herd_store::Error>(policy_ack(v, &h)))
            .wait()
            .unwrap()
    }

    #[test]
    fn only_the_owners_ack_or_herdds_own_install_vouches_for_policy_toml() {
        let dir = herd_testkit::test_dir();
        let (store, _) = Store::open(OpenOptions::new(
            dir.path().join("herd.db"),
            "7f3a9c21",
            "example",
        ))
        .unwrap();
        assert!(check(&store, "sha256:aa").is_err(), "nothing recorded");
        record(
            &store,
            Origin::owner(),
            EventKind::PolicyLoosened,
            "sha256:aa",
        );
        assert_eq!(check(&store, "sha256:aa"), Ok(()));
        assert!(check(&store, "sha256:bb").is_err(), "other content");
        record(
            &store,
            Origin::herdd(),
            EventKind::PolicyTightened,
            "sha256:bb",
        );
        assert_eq!(
            check(&store, "sha256:bb"),
            Ok(()),
            "herdd's recorded install"
        );
        // The same row and hash, but the event is not the owner's on the web.
        record(
            &store,
            Origin::local(Channel::Socket),
            EventKind::PolicyLoosened,
            "sha256:cc",
        );
        assert!(check(&store, "sha256:cc").is_err());
        record(
            &store,
            Origin::herdd(),
            EventKind::PolicyLoosened,
            "sha256:dd",
        );
        assert!(check(&store, "sha256:dd").is_err());
    }

    #[test]
    fn the_lock_key_is_the_same_before_and_after_the_socket_exists() {
        let dir = herd_testkit::test_dir();
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // Before herdr made its socket: the path through the symlink and the real one.
        let before = lock_key(&link.join("herdr.sock"));
        assert_eq!(before, lock_key(&real.join("herdr.sock")));
        // After: the same key.
        let _l = std::os::unix::net::UnixListener::bind(real.join("herdr.sock")).unwrap();
        assert_eq!(lock_key(&link.join("herdr.sock")), before);
    }
}
