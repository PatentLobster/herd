//! The digest (profile.md section 2, `[digest]`): once a day at `at` (local time) herdd writes
//! a plain summary of the last 24 hours to `file` (`""` = `state/generated/digest.md`):
//! what started, what finished, what merged, what needs the owner now, and what failed.
//!
//! A projection like the status files (P7, I10): naming the file in the acknowledged profile
//! is the consent, there is no command. Written only under `state/generated/` or a
//! `paths.write_roots` entry (resolved), only over a file that does not exist or starts with
//! herd's digest header for this machine and profile, by a temporary file and a rename in the
//! same folder. Each day's write is a `counters` row `digest` (its window the day's
//! scheduled time) with `file.written` in the same transaction, so a restart neither writes
//! the day twice nor skips it: a day herdd was down at `at` is written once when it starts.
//! A refused write raises one notice for that day. It is the owner's morning brief: what
//! started, finished and merged, what waits, what failed. When herd's supervisor woke that
//! day, a "Supervisor" heading lists every decision it made, with what came of each `act`,
//! and a "Decided without you" heading lists what it filed that took effect without the
//! owner's click, each with whether it can be undone on the board.
//!
//! The desk brief (profile.md section 5, "The desk brief"): when the acknowledged profile has
//! `templates/brief.md`, the same pass renders it with this digest in it and writes it beside
//! the digest as `brief.md`, by the same rules (P7), with a header of its own. It is the morning
//! brief with room for what the owner's assistant knows from its own connectors; herd fills
//! in only its own part.

use std::path::PathBuf;
use std::sync::Arc;

use herd_profile::schedule;
use herd_profile::ActiveProfile;
use herd_protocol::{format_ms, CommandStatus, EventKind, Ms, SessionState, Since};
use herd_store::model::{CommandFilter, EventDraft, EventQuery, Origin, SessionFilter};

use crate::state::Shared;
use crate::status::{put, Put, HEADER_PREFIX};

/// What the digest pass remembers while herdd runs (nothing that matters across restarts).
#[derive(Default)]
pub(crate) struct DigestState {
    /// The day last looked at, so a refused write is not tried again every tick.
    tried: Option<Ms>,
}

/// The first line of the digest: names machine and profile (P7).
pub(crate) fn header(machine: &str, profile: &str) -> String {
    let profile = profile.replace("--", "- -");
    format!(
        "{HEADER_PREFIX} (machine {machine}, profile {profile}): the daily digest; herd rewrites it each day at [digest].at. -->"
    )
}

/// The first line of the desk brief: names machine and profile (P7).
pub(crate) fn brief_header(machine: &str, profile: &str) -> String {
    let profile = profile.replace("--", "- -");
    format!(
        "{HEADER_PREFIX} (machine {machine}, profile {profile}): the desk brief; herd rewrites it each day at [digest].at from templates/brief.md. -->"
    )
}

/// The digest's text without herd's header line and its title: what `{digest}` holds.
fn body(digest: &str) -> &str {
    let mut rest = digest;
    for _ in 0..2 {
        rest = rest.split_once('\n').map_or("", |(_, r)| r);
    }
    rest.trim_matches('\n')
}

/// The desk brief's text: its header, then `templates/brief.md` with the digest in it. `None`
/// when the profile has no `brief.md`; Err says why it can't be rendered.
pub(crate) fn brief(
    profile: &ActiveProfile,
    header: &str,
    digest: &str,
    day: &str,
    digest_file: &str,
) -> Result<Option<String>, String> {
    let vars = std::collections::BTreeMap::from([
        ("day", day.to_string()),
        ("digest", body(digest).to_string()),
        ("digest_file", digest_file.to_string()),
    ]);
    match herd_profile::template::render_brief(&profile.templates, &vars) {
        Ok(Some(text)) => Ok(Some(format!("{header}\n{text}"))),
        Ok(None) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The counts and lines of one digest.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) started: Vec<String>,
    pub(crate) finished: Vec<String>,
    /// Items done because their pull request merged.
    pub(crate) merged: Vec<String>,
    pub(crate) needs_you: Vec<String>,
    pub(crate) failed: Vec<String>,
    pub(crate) rules: usize,
    /// Every decision of herd's supervisor, `silent` ones and wakes with no answer included:
    /// never cut, a day has at most its `max_wakes` of them.
    pub(crate) supervisor: Vec<String>,
    /// What it filed that took effect without the owner's click.
    pub(crate) without_you: Vec<String>,
    /// How often the supervisor woke.
    pub(crate) wakes: usize,
}

const MAX_LINES: usize = 50;
const MAX_EVENTS: usize = 50_000;

fn push(v: &mut Vec<String>, s: String) {
    if v.len() < MAX_LINES {
        v.push(s);
    }
}

fn one_line(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(160)
        .collect();
    t.trim().to_string()
}

/// The first seq at or after `since` (binary search on the event times; the log is in
/// time order).
pub(crate) fn first_seq(v: &herd_store::View<'_>, since: Ms) -> herd_store::Result<Option<i64>> {
    let oldest = v.oldest()?.seq;
    let head = v.head()?.seq;
    if head <= 0 {
        return Ok(None);
    }
    let (mut lo, mut hi) = (oldest.max(1), head + 1);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match v.event_at(mid)? {
            Some(e) if e.ts >= since => hi = mid,
            Some(_) => lo = mid + 1,
            None => lo = mid + 1,
        }
    }
    Ok((lo <= head).then_some(lo))
}

/// Reads the last day from the store.
pub(crate) fn collect(v: &herd_store::View<'_>, now: Ms) -> herd_store::Result<Summary> {
    let mut s = Summary::default();
    let since = now - 86_400_000;
    if let Some(first) = first_seq(v, since)? {
        let epoch = v.head()?.epoch;
        let mut cursor = herd_protocol::Cursor {
            epoch,
            seq: first - 1,
        };
        let mut read = 0;
        loop {
            let page = v.events(&EventQuery::since(Since::Cursor(cursor.clone())).limit(1000))?;
            for e in &page.events {
                read += 1;
                let p = e.payload.to_value();
                let who = e.session_id.clone().unwrap_or_default();
                let at = format_ms(e.ts);
                match EventKind::parse(&e.kind) {
                    Ok(EventKind::SessionStarted) => {
                        let name = v
                            .session(&who)?
                            .map(|r| {
                                format!(
                                    "{} ({})",
                                    r.name.unwrap_or_else(|| r.id.clone()),
                                    r.role.unwrap_or_else(|| "unmanaged".into())
                                )
                            })
                            .unwrap_or(who.clone());
                        push(&mut s.started, format!("{at}  {name}"));
                    }
                    Ok(EventKind::SessionFinished) => {
                        push(
                            &mut s.finished,
                            format!("{at}  session {who} said it is finished"),
                        );
                    }
                    Ok(EventKind::ItemState)
                        if p["to"] == "done"
                            && p["why"].as_str().is_some_and(|w| w.contains("merged")) =>
                    {
                        push(
                            &mut s.merged,
                            format!(
                                "{at}  item {} ({})",
                                e.item_id.clone().unwrap_or_default(),
                                one_line(p["why"].as_str().unwrap_or_default())
                            ),
                        );
                    }
                    Ok(EventKind::ItemState)
                        if matches!(p["to"].as_str(), Some("done") | Some("closed")) =>
                    {
                        push(
                            &mut s.finished,
                            format!(
                                "{at}  item {} is {}",
                                e.item_id.clone().unwrap_or_default(),
                                p["to"].as_str().unwrap_or_default()
                            ),
                        );
                    }
                    Ok(EventKind::CmdFinished)
                        if matches!(p["status"].as_str(), Some("failed") | Some("unknown")) =>
                    {
                        push(
                            &mut s.failed,
                            format!(
                                "{at}  {} {} ended {}{}",
                                p["kind"].as_str().unwrap_or_default(),
                                p["command"].as_str().unwrap_or_default(),
                                p["status"].as_str().unwrap_or_default(),
                                p["reason"]
                                    .as_str()
                                    .map(|r| format!(" ({})", one_line(r)))
                                    .unwrap_or_default()
                            ),
                        );
                    }
                    Ok(EventKind::RuleFired) => s.rules += 1,
                    Ok(EventKind::SupervisorDecided) => {
                        s.wakes += 1;
                        s.supervisor.push(decision_line(&at, &p));
                    }
                    _ => {}
                }
            }
            if !page.more || page.events.is_empty() || read >= MAX_EVENTS {
                break;
            }
            cursor = page.next;
        }
    }
    // What the supervisor filed that ran without the owner, as the board lists it.
    for d in crate::supervisor::decided(v, now)?.iter().rev() {
        let about = d["item"].as_str().or(d["session"].as_str()).unwrap_or("");
        let undo = if d["undone"] == true {
            "undone".to_string()
        } else if let Some(label) = d["undo"]["label"].as_str() {
            format!("undo on the board: {label}")
        } else {
            format!(
                "can't be undone: {}",
                d["why_not"].as_str().unwrap_or("no undo")
            )
        };
        s.without_you.push(format!(
            "{}  {} {about}{} ({undo})",
            d["at"].as_str().unwrap_or_default(),
            d["kind"].as_str().unwrap_or_default(),
            d["text"]
                .as_str()
                .map(|t| format!(": {}", one_line(t)))
                .unwrap_or_default()
        ));
    }
    // What needs the owner now: waiting commands and blocked sessions.
    for c in v.commands(&CommandFilter::default().statuses(&[CommandStatus::Suggested]))? {
        push(
            &mut s.needs_you,
            format!(
                "{} {} waits for you{}",
                c.kind,
                c.id,
                c.reason
                    .as_deref()
                    .map(|r| format!(" ({})", one_line(r)))
                    .unwrap_or_default()
            ),
        );
    }
    for x in v.sessions(&SessionFilter {
        states: vec![SessionState::Live],
        ..SessionFilter::default()
    })? {
        if x.role.is_some() && x.status.as_str() == "blocked" {
            push(
                &mut s.needs_you,
                format!(
                    "session {} is blocked{}",
                    x.name.unwrap_or(x.id),
                    x.blocked_text
                        .as_deref()
                        .map(|t| format!(": {}", one_line(t)))
                        .unwrap_or_default()
                ),
            );
        }
    }
    Ok(s)
}

/// One line of the "Supervisor" heading: the signal, the decision and its line, and for an
/// `act` what it suggested or what came of the command herd filed for it.
fn decision_line(at: &str, p: &serde_json::Value) -> String {
    let signal = p["signal"].as_str().unwrap_or("wake");
    let Some(d) = p["decision"].as_str() else {
        return format!(
            "{at}  {signal}: no answer ({})",
            one_line(
                p["reason"]
                    .as_str()
                    .or(p["error"].as_str())
                    .unwrap_or("failed")
            )
        );
    };
    let mut line = format!("{at}  {signal}: {d}");
    if let Some(t) = p["text"].as_str().filter(|t| !t.is_empty()) {
        line.push_str(&format!(": {}", one_line(t)));
    }
    if p["filed"].is_object() {
        line.push_str(&format!(
            " ({})",
            one_line(&crate::supervisor::outcome_line(&p["filed"]))
        ));
    } else if let Some(c) = p["command"].as_str() {
        line.push_str(&format!(" (suggests `{}`)", one_line(c)));
    }
    line
}

/// The digest's text: plain lines under five headings, and two more for the supervisor.
pub(crate) fn render(s: &Summary, header: &str, day: &str, now: Ms) -> String {
    let mut out = format!(
        "{header}\n# herd digest, {day}\n\nThe 24 hours before {}.\n",
        format_ms(now)
    );
    let mut section = |title: &str, lines: &[String], none: &str| {
        out.push_str(&format!("\n## {title} ({})\n\n", lines.len()));
        if lines.is_empty() {
            out.push_str(none);
            out.push('\n');
        }
        for l in lines {
            out.push_str("- ");
            out.push_str(l);
            out.push('\n');
        }
    };
    section("Started", &s.started, "Nothing started.");
    section("Finished", &s.finished, "Nothing finished.");
    section("Merged", &s.merged, "Nothing merged.");
    section("Needs you", &s.needs_you, "Nothing waits for you.");
    section("Failed", &s.failed, "Nothing failed.");
    if s.wakes > 0 {
        section(
            "Supervisor",
            &s.supervisor,
            "herd's supervisor did not wake.",
        );
    }
    if s.wakes > 0 || !s.without_you.is_empty() {
        section(
            "Decided without you",
            &s.without_you,
            "herd's supervisor ran nothing without you.",
        );
    }
    out.push_str(&format!("\nRules fired: {}.\n", s.rules));
    if s.wakes > 0 {
        out.push_str(&format!("Supervisor wakes: {}.\n", s.wakes));
    }
    out
}

/// The digest file: `[digest].file`, or `state/generated/digest.md`.
fn target(shared: &Shared, file: &str) -> PathBuf {
    if file.is_empty() {
        shared.home.generated_dir().join("digest.md")
    } else {
        PathBuf::from(file)
    }
}

/// One digest pass: writes the day's digest once its time came.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    let Some(pt) = profile.profile.clone().filter(|_| profile.acked) else {
        return;
    };
    let Some(minute) = schedule::hhmm_minutes(&pt.digest.at) else {
        return;
    };
    let now = shared.now();
    let zone = shared.zone.clone();
    let off = move |t: Ms| zone.offset_s(t);
    let Some(day) = schedule::latest_at(minute, &[true; 7], now, &off) else {
        return;
    };
    if crate::state::lock(&shared.digest).tried == Some(day) {
        return;
    }
    let last = shared
        .store
        .read(|v| v.counter_latest("digest"))
        .await
        .ok()
        .flatten()
        .map(|x| x.0);
    // A digest time before the acknowledged profile.toml came into force is not owed (the
    // first acknowledgement, or a profile that just named a digest).
    let known = shared
        .store
        .read(|v| v.policy("ack:profile.toml"))
        .await
        .ok()
        .flatten()
        .map(|p| p.set_at);
    let not_owed = last.is_none() && known.is_some_and(|k| day < k);
    if last.is_some_and(|l| l >= day) || not_owed {
        crate::state::lock(&shared.digest).tried = Some(day);
        return;
    }
    crate::state::lock(&shared.digest).tried = Some(day);
    let summary = match shared.store.read(move |v| collect(v, now)).await {
        Ok(s) => s,
        Err(_) => return,
    };
    let local_day = {
        let local = day + i64::from(off(day)) * 1000;
        format_ms(local)[..10].to_string()
    };
    let hdr = header(&shared.machine, &profile.name);
    let text = render(&summary, &hdr, &local_day, now);
    let path = target(shared, &pt.digest.file);
    let shown = path.to_string_lossy().into_owned();
    // The desk brief, beside the digest, from the same text.
    let brief_path = path.with_file_name("brief.md");
    let brief_hdr = brief_header(&shared.machine, &profile.name);
    let brief_text = if brief_path == path {
        Err("[digest].file is named brief.md, the desk brief's own name".to_string())
    } else {
        brief(profile, &brief_hdr, &text, &local_day, &shown)
    };
    let generated = shared.home.generated_dir();
    let write_roots = pt.paths.write_roots.clone();
    let tmp = format!(".digest.{}.tmp", shared.random_hex(6));
    let brief_tmp = format!(".brief.{}.tmp", shared.random_hex(6));
    let p2 = path.clone();
    let b2 = brief_path.clone();
    let (res, brief_res) = tokio::task::spawn_blocking(move || {
        let _ = std::fs::create_dir_all(&generated);
        let mut roots: Vec<PathBuf> = write_roots
            .iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .collect();
        if let Ok(g) = std::fs::canonicalize(&generated) {
            roots.push(g);
        }
        let res = put(&p2, &text, &roots, &hdr, &tmp);
        // No brief without its digest: the digest's own notice says why.
        let brief_res = match brief_text {
            _ if !matches!(res, Ok(Put::Wrote | Put::Same)) => None,
            Ok(Some(t)) => Some(put(&b2, &t, &roots, &brief_hdr, &brief_tmp)),
            Ok(None) => None,
            Err(why) => Some(Err(why)),
        };
        (res, brief_res)
    })
    .await
    .unwrap_or_else(|e| (Err(e.to_string()), None));
    let brief_shown = brief_path.to_string_lossy().into_owned();
    let _ = shared
        .store
        .write(Origin::herdd(), move |tx| {
            tx.count("digest", day)?;
            match brief_res {
                None => {}
                Some(Ok(Put::NoFolder)) => {}
                Some(Ok(_)) => {
                    tx.append_event(
                        EventDraft::new(EventKind::FileWritten)
                            .field("path", brief_shown.as_str())
                            .field("what", "brief"),
                    )?;
                }
                Some(Err(why)) => {
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised)
                            .field("kind", "digest")
                            .field(
                                "text",
                                format!("herd did not write the desk brief {brief_shown}: {why}"),
                            ),
                    )?;
                }
            }
            match res {
                Ok(crate::status::Put::NoFolder) => tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "digest")
                        .field(
                            "text",
                            format!(
                                "herd did not write the digest {shown}: its folder is not there"
                            ),
                        ),
                ),
                Ok(_) => tx.append_event(
                    EventDraft::new(EventKind::FileWritten)
                        .field("path", shown.as_str())
                        .field("what", "digest"),
                ),
                Err(why) => tx.append_event(
                    EventDraft::new(EventKind::NoticeRaised)
                        .field("kind", "digest")
                        .field(
                            "text",
                            format!("herd did not write the digest {shown}: {why}"),
                        ),
                ),
            }
            .map(drop)
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_is_plain_text_under_five_headings() {
        let s = Summary {
            started: vec!["2026-11-30T08:00:00.000Z  r-check (routine)".into()],
            failed: vec![],
            ..Summary::default()
        };
        let t = render(&s, &header("7f3a9c21", "example"), "2026-11-30", 0);
        assert!(t.starts_with(HEADER_PREFIX));
        assert!(t.contains("## Started (1)\n\n- 2026-11-30T08:00:00.000Z  r-check (routine)"));
        assert!(t.contains("## Failed (0)\n\nNothing failed."));
        assert!(t.contains("## Needs you (0)"));
        assert!(t.contains("## Merged (0)\n\nNothing merged."));
        assert!(t.contains("Rules fired: 0."));
        assert!(!t.contains("Supervisor") && !t.contains("without you"));
        let s = Summary {
            supervisor: vec![
                "2026-11-30T09:00:00.000Z  ready_idle: digest: w-1 waits on CI".into(),
            ],
            wakes: 2,
            ..Summary::default()
        };
        let t = render(&s, &header("7f3a9c21", "example"), "2026-11-30", 0);
        assert!(t.contains("## Supervisor (1)\n\n- 2026-11-30T09:00:00.000Z  ready_idle: digest"));
        assert!(t.contains("## Decided without you (0)\n\nherd's supervisor ran nothing"));
        assert!(t.contains("Supervisor wakes: 2."));
    }

    #[test]
    fn the_brief_is_the_template_with_the_digest_in_it() {
        let digest = render(
            &Summary {
                merged: vec![
                    "2026-11-30T07:00:00.000Z  item demo/3a (example-org/app#7 merged)".into(),
                ],
                ..Summary::default()
            },
            &header("7f3a9c21", "example"),
            "2026-11-30",
            0,
        );
        let mut p = ActiveProfile::defaults("example");
        let hdr = brief_header("7f3a9c21", "example");
        // No template: no brief.
        assert_eq!(brief(&p, &hdr, &digest, "2026-11-30", "/d.md"), Ok(None));
        p.templates = herd_profile::template::Templates::from_map(
            [(
                "brief.md".to_string(),
                "# Brief {day}\n\n{digest}\n\nFrom {digest_file}.\n\n## Calendar\n".to_string(),
            )]
            .into(),
        );
        let b = brief(&p, &hdr, &digest, "2026-11-30", "/d.md")
            .unwrap()
            .unwrap();
        assert!(
            b.starts_with(&format!("{hdr}\n# Brief 2026-11-30\n\nThe 24 hours before")),
            "{b}"
        );
        assert!(
            b.contains("## Merged (1)\n\n- 2026-11-30T07:00:00.000Z  item demo/3a"),
            "{b}"
        );
        assert!(
            b.ends_with("Rules fired: 0.\n\nFrom /d.md.\n\n## Calendar\n"),
            "{b}"
        );
        // The digest's own header and title stay out.
        assert!(!b.contains("herd digest, 2026-11-30"), "{b}");
        assert_eq!(b.matches(HEADER_PREFIX).count(), 1, "{b}");
        assert_ne!(hdr, header("7f3a9c21", "example"));
    }

    #[test]
    fn every_supervisor_decision_is_one_line() {
        use serde_json::json;
        let at = "2026-11-30T09:00:00.000Z";
        let silent = json!({"signal": "ready_idle", "decision": "silent"});
        assert_eq!(
            decision_line(at, &silent),
            format!("{at}  ready_idle: silent")
        );
        let failed = json!({"signal": "breaker", "error": "timeout", "reason": "timed out"});
        assert_eq!(
            decision_line(at, &failed),
            format!("{at}  breaker: no answer (timed out)")
        );
        let on_call = json!({"signal": "needs_user", "decision": "act", "text": "start 3c",
                             "command": "herd spawn demo/3c"});
        assert!(decision_line(at, &on_call).ends_with("(suggests `herd spawn demo/3c`)"));
        let ran = json!({"signal": "needs_user", "decision": "act", "text": "stop w-1",
                         "filed": {"kind": "session.close", "filed": true, "status": "done"}});
        assert!(decision_line(at, &ran).ends_with("(session.close ran without you)"));
        let refused = json!({"signal": "ready_idle", "decision": "act", "text": "go",
                             "filed": {"kind": "pr.merge", "filed": false,
                                       "reason": "not_allowed", "message": "never pr.merge"}});
        assert!(
            decision_line(at, &refused).ends_with("(herd did not file pr.merge: never pr.merge)")
        );
    }
}
