//! What applies at once and what waits (profile.md section 4).
//!
//! herdd runs on the acknowledged copy in `state/acked/`. [`scan`] compares every profile
//! file with its acknowledged copy and classifies the change; free and tightening changes
//! are installed at once, guarded ones wait for the owner's `ack` in the web app. With no
//! acknowledged copy a file is guarded (herdd files one first `ack` listing every file
//! of [`scan`], in its stable sorted order).

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use herd_protocol::{CommandKind, Home, Level};
use sha2::{Digest, Sha256};

use crate::files::{self, BackpressureCfg, BreakersCfg, PolicyToml, ProfileError, ProfileToml};
use crate::harness;
use crate::policy::compiled_default;
use crate::template;

/// Which valid changes wait for the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckRule {
    /// Every guarded change waits for the owner's approve in the web app, with a diff per
    /// changed file; one approve covers the files that wait together.
    WaitForClick,
    /// Only `rules.toml` waits; every other valid change applies at once with a notice.
    RulesOnly,
}

/// The [`AckRule`] herd runs with.
pub const ACK_RULE: AckRule = AckRule::WaitForClick;

/// The `content_hash` that acknowledges a file's removal: the live file is gone and
/// [`install_acked`] removes the acknowledged copy.
pub const ABSENT: &str = "absent";

/// How a live file differs from its acknowledged copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeClass {
    /// Same bytes.
    Unchanged,
    /// Only free keys (or only comments) changed: applies at once.
    Free,
    /// Only tightening changes (and free ones): applies at once.
    Tighten,
    /// Anything else, a new file, or no acknowledged copy: waits for the owner.
    Guarded,
}

/// One profile file as `scan` saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileState {
    /// Path relative to `profile/` (`policy.toml`, `templates/nudges/ci.txt`).
    pub rel: String,
    /// `sha256:<hex>` of the live file; `None` when it was removed.
    pub live_hash: Option<String>,
    /// `sha256:<hex>` of the acknowledged copy; `None` when there is none.
    pub acked_hash: Option<String>,
    /// The change.
    pub class: ChangeClass,
    /// Validation errors of the live file; a file with errors is never installed.
    pub errors: Vec<ProfileError>,
    /// Warnings about the live file ([`file_warnings`]): it loads and may be acknowledged,
    /// but has something herd ignores.
    pub warnings: Vec<ProfileError>,
}

impl FileState {
    /// The hash to acknowledge: the live hash, or [`ABSENT`] for a removed file.
    pub fn ack_hash(&self) -> String {
        self.live_hash.clone().unwrap_or_else(|| ABSENT.to_string())
    }
}

/// `sha256:<lowercase hex>`.
pub fn content_hash(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(7 + 64);
    s.push_str("sha256:");
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Whether `rel` names a profile file herd reads: `profile.toml`, `policy.toml`,
/// `rules.toml`, `templates/**`, `harness/*.toml`; relative, no `.` or `..` parts, no part
/// starting with `.`.
pub fn is_profile_file(rel: &str) -> bool {
    let p = Path::new(rel);
    let normal = !rel.is_empty()
        && !rel.contains('\\')
        && p.components().all(|c| matches!(c, Component::Normal(_)))
        && rel
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'));
    if !normal {
        return false;
    }
    match rel {
        "profile.toml" | "policy.toml" | "rules.toml" => true,
        r if r.starts_with("templates/") => true,
        r => r
            .strip_prefix("harness/")
            .is_some_and(|n| !n.contains('/') && n.ends_with(".toml")),
    }
}

fn walk(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) -> io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in entries {
        let e = e?;
        let Some(name) = e.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = std::fs::metadata(e.path())?;
        if meta.is_dir() {
            walk(&e.path(), &rel, out)?;
        } else if meta.is_file() && is_profile_file(&rel) {
            out.insert(rel);
        }
    }
    Ok(())
}

/// The profile files under a directory laid out like `profile/`, sorted.
pub(crate) fn list(dir: &Path) -> io::Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for f in ["profile.toml", "policy.toml", "rules.toml"] {
        let p = dir.join(f);
        if std::fs::metadata(&p).is_ok_and(|m| m.is_file()) {
            out.insert(f.to_string());
        }
    }
    walk(&dir.join("templates"), "templates", &mut out)?;
    walk(&dir.join("harness"), "harness", &mut out)?;
    Ok(out)
}

fn read_opt(p: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Validation errors of one live file that need no other file.
pub fn file_errors(rel: &str, bytes: &[u8]) -> Vec<ProfileError> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return vec![ProfileError::new(rel, None, "not UTF-8")];
    };
    let result = match rel {
        "profile.toml" => files::parse_profile(text).map(|_| ()),
        "policy.toml" => files::parse_policy(text).and_then(|p| {
            let e = files::retired_errors(&p);
            if e.is_empty() {
                Ok(())
            } else {
                Err(e)
            }
        }),
        "rules.toml" => files::parse_rules(text).map(|_| ()),
        r if r.ends_with(".override.toml") && r.starts_with("harness/") => {
            harness::parse_override(r, text).map(|_| ())
        }
        r if r.starts_with("harness/") => harness::Manifest::parse(r, text).map(|_| ()),
        r => match r.strip_prefix("templates/") {
            Some(t) => {
                let e = template::check_file(t, text);
                if e.is_empty() {
                    Ok(())
                } else {
                    Err(e)
                }
            }
            None => Err(vec![ProfileError::new(r, None, "not a profile file")]),
        },
    };
    result.err().unwrap_or_default()
}

/// Warnings about one live file: a table herd no longer has and ignores (`[phone]` in
/// `profile.toml`). A warning never keeps a file from loading or being acknowledged; the
/// change's summary and herdd's start say it ([`files::retired_warnings`]).
pub fn file_warnings(rel: &str, bytes: &[u8]) -> Vec<ProfileError> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    match rel {
        "profile.toml" => files::parse_profile(text)
            .map(|p| files::retired_warnings(&p))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The largest profile file the owner may edit in the web app's review (and the largest
/// one herdd hands out for editing): the diff cap.
pub const EDIT_MAX: usize = crate::diff::DIFF_CAP;

/// Checks the owner's edited copy of one profile file exactly as herd checks the live file
/// when it loads it ([`file_errors`]), within [`EDIT_MAX`], and gives each error the line it
/// is on where that can be told: the parser's position for a TOML syntax or schema error,
/// the line of the named key for a validation error, the first line that uses an unknown
/// template variable or fragment. Empty = the copy may be acknowledged.
pub fn check_edit(rel: &str, bytes: &[u8]) -> Vec<ProfileError> {
    if !is_profile_file(rel) {
        return vec![ProfileError::new(rel, None, "not a profile file")];
    }
    if bytes.len() > EDIT_MAX {
        return vec![ProfileError::new(
            rel,
            None,
            format!("the edited copy is larger than {} KiB", EDIT_MAX / 1024),
        )];
    }
    let mut errors = file_errors(rel, bytes);
    let Ok(text) = std::str::from_utf8(bytes) else {
        return errors;
    };
    let is_toml = rel.ends_with(".toml");
    for e in &mut errors {
        if e.line.is_some() {
            continue;
        }
        e.line = if is_toml {
            e.key.as_deref().and_then(|k| files::key_line(text, k))
        } else {
            template_line(text, &e.message)
        };
    }
    errors
}

/// The first line of a template that holds what an error message names in braces
/// (`unknown variable {x}`, `unknown fragment {fragment:x}`); the last line with text for
/// the end-of-text rule; the first line for the pointer rule.
fn template_line(text: &str, message: &str) -> Option<u32> {
    let line_of = |i: usize| u32::try_from(i + 1).ok();
    if let (Some(a), Some(b)) = (message.find('{'), message.rfind('}')) {
        if a < b {
            let needle = &message[a..=b];
            return text
                .lines()
                .position(|l| l.contains(needle))
                .and_then(line_of);
        }
    }
    if message.contains("may not end in") {
        let lines: Vec<&str> = text.lines().collect();
        return lines
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .and_then(line_of);
    }
    if message.contains("the pointer is") {
        return Some(1);
    }
    None
}

/// Every file under `profile/` and every acknowledged copy whose live file is gone, sorted
/// by path, with hashes, class and validation errors.
pub fn scan(home: &Home) -> io::Result<Vec<FileState>> {
    let live_dir = home.profile_dir();
    let acked_dir = home.acked_dir();
    let mut rels = list(&live_dir)?;
    rels.extend(list(&acked_dir)?);
    let mut out = Vec::with_capacity(rels.len());
    for rel in rels {
        let live = read_opt(&live_dir.join(&rel))?;
        let acked = read_opt(&acked_dir.join(&rel))?;
        let live_hash = live.as_deref().map(content_hash);
        let acked_hash = acked.as_deref().map(content_hash);
        let warnings = live
            .as_deref()
            .map(|l| file_warnings(&rel, l))
            .unwrap_or_default();
        let (class, errors) = match (&live, &acked) {
            (None, None) => continue,
            (None, Some(a)) => (
                classify_removal(&rel, &String::from_utf8_lossy(a)),
                Vec::new(),
            ),
            (Some(l), a) => {
                let errors = file_errors(&rel, l);
                let a_text = a.as_deref().map(String::from_utf8_lossy);
                let l_text = String::from_utf8_lossy(l);
                (classify(&rel, a_text.as_deref(), &l_text), errors)
            }
        };
        out.push(FileState {
            rel,
            live_hash,
            acked_hash,
            class,
            errors,
            warnings,
        });
    }
    Ok(out)
}

/// The class of a change under [`ACK_RULE`]. No acknowledged copy: `Guarded`.
pub fn classify(rel: &str, acked: Option<&str>, live: &str) -> ChangeClass {
    classify_with(ACK_RULE, rel, acked, live)
}

/// The class of a change under a given acknowledgement rule.
pub fn classify_with(rule: AckRule, rel: &str, acked: Option<&str>, live: &str) -> ChangeClass {
    let Some(acked) = acked else {
        return ChangeClass::Guarded;
    };
    if acked == live {
        return ChangeClass::Unchanged;
    }
    if rule == AckRule::RulesOnly {
        return if rel == "rules.toml" {
            ChangeClass::Guarded
        } else {
            ChangeClass::Free
        };
    }
    match rel {
        "profile.toml" => match (files::parse_profile(acked), files::parse_profile(live)) {
            (Ok(a), Ok(l)) => classify_profile(&a, &l),
            _ => ChangeClass::Guarded,
        },
        "policy.toml" => match (files::parse_policy(acked), files::parse_policy(live)) {
            (Ok(a), Ok(l)) => classify_policy(&a, &l),
            _ => ChangeClass::Guarded,
        },
        r if r.starts_with("harness/") => classify_harness(r, acked, Some(live)),
        _ => ChangeClass::Guarded,
    }
}

/// The class of a removed file under [`ACK_RULE`]: guarded, except an override that set
/// nothing but `[probe].newer` (taking it out only tightens).
fn classify_removal(rel: &str, acked: &str) -> ChangeClass {
    if ACK_RULE == AckRule::WaitForClick && rel.starts_with("harness/") {
        classify_harness(rel, acked, None)
    } else {
        ChangeClass::Guarded
    }
}

/// Direction in a harness file (`live` None: the file was removed). `[probe].newer` taken
/// out, or narrowed from `minor` to `patch`, with nothing else in the file changed, tightens;
/// so does removing an override that set nothing but `newer`. Anything else is guarded, as
/// every other change to a manifest is.
fn classify_harness(rel: &str, acked: &str, live: Option<&str>) -> ChangeClass {
    fn narrowed<T: PartialEq>(
        a: Option<(T, Option<harness::Newer>)>,
        l: Option<(T, Option<harness::Newer>)>,
    ) -> ChangeClass {
        match (a, l) {
            (Some((a, an)), Some((l, ln))) if a == l && an.is_some() && ln < an => {
                ChangeClass::Tighten
            }
            _ => ChangeClass::Guarded,
        }
    }
    if rel.ends_with(".override.toml") {
        // The override without `newer`, a `[probe]` left empty counted as none.
        let split = |text: &str| {
            let mut o = harness::parse_override(rel, text).ok()?;
            let newer = o.probe.as_mut().and_then(|p| p.newer.take());
            if o.probe.as_ref().is_some_and(|p| p.tested.is_none()) {
                o.probe = None;
            }
            Some((o, newer))
        };
        let live = match live {
            Some(l) => split(l),
            None => Some((harness::ManifestOverride::default(), None)),
        };
        narrowed(split(acked), live)
    } else {
        let split = |text: &str| {
            let mut m = harness::Manifest::parse(rel, text).ok()?;
            let newer = m.probe.newer.take();
            Some((m, newer))
        };
        narrowed(split(acked), live.and_then(split))
    }
}

/// Free in `profile.toml`: `[layout]`, `[web]`, `[digest].at`, the poll and time numbers of
/// `[forge]` and `[watch]`, `linear.poll_s` and `intake.poll_s` (their bounds are checked by
/// validation). Direction: `intake.labellers` (a login taken out tightens, a new one waits),
/// `review.never_mention` (new handles tighten) and `[notices]` (taking out `argv`, or a lower
/// `timeout_s`, tightens). The retired `[phone]` table is free: herd ignores it. Everything
/// else is guarded.
fn classify_profile(a: &ProfileToml, l: &ProfileToml) -> ChangeClass {
    // Make the free and direction keys equal; whatever differs then is guarded.
    let neutral = |p: &ProfileToml| {
        let mut p = p.clone();
        p.layout = Default::default();
        p.web = Default::default();
        p.digest.at = String::new();
        p.forge.poll_active_s = 0;
        p.forge.poll_quiet_s = 0;
        let w = &mut p.watch;
        w.herdr_poll_ms = 0;
        w.idle_stuck_min = 0;
        w.stale_days = 0;
        w.facts_max_age_s = 0;
        w.suggestion_ttl_h = 0;
        w.wake_grace_s = 0;
        w.unread_min = 0;
        w.spool_max_age_d = 0;
        p.review.never_mention = Vec::new();
        p.retired_phone = false;
        p.notices = Default::default();
        p.linear.poll_s = 0;
        p.intake.poll_s = 0;
        p.intake.labellers = Vec::new();
        p
    };
    if neutral(a) != neutral(l) {
        return ChangeClass::Guarded;
    }
    let mut class = classify_notices(&a.notices, &l.notices);
    if a.review.never_mention != l.review.never_mention {
        let had: BTreeSet<&String> = a.review.never_mention.iter().collect();
        let has: BTreeSet<&String> = l.review.never_mention.iter().collect();
        class = class.max(if has.is_superset(&had) {
            ChangeClass::Tighten
        } else {
            ChangeClass::Guarded
        });
    }
    // Who may hand herd an issue: a login taken out tightens, a new one waits.
    if a.intake.labellers != l.intake.labellers {
        let low =
            |v: &[String]| -> BTreeSet<String> { v.iter().map(|x| x.to_lowercase()).collect() };
        let (had, has) = (low(&a.intake.labellers), low(&l.intake.labellers));
        class = class.max(if has.is_subset(&had) {
            ChangeClass::Tighten
        } else {
            ChangeClass::Guarded
        });
    }
    class
}

/// Direction in `[notices]`: where notices go. Taking the program out (`argv = []`), or a
/// lower `timeout_s` for the same program, tightens; a new or other program, or a higher
/// timeout, waits for the owner.
fn classify_notices(a: &crate::files::NoticesCfg, l: &crate::files::NoticesCfg) -> ChangeClass {
    if a == l {
        return ChangeClass::Free;
    }
    let off = l.argv.is_empty();
    let shorter = l.argv == a.argv && l.timeout_s <= a.timeout_s;
    if off || shorter {
        ChangeClass::Tighten
    } else {
        ChangeClass::Guarded
    }
}

fn level_of(p: &PolicyToml, k: CommandKind) -> Option<Level> {
    p.levels.get(&k).copied().or_else(|| compiled_default(k))
}

/// Direction in `policy.toml`: a lower level, a new or lower cap, a new deny entry, a
/// smaller away set or window, a lower `local.start`, a narrower lane, `[dispatch]` or
/// `[cleanup]` or `[reviews]` taken out, a lower or removed `dispatch.max_workers`, fewer
/// `reviews.rounds`, a new or lower `dispatch.max_workers_per_plan`, a new or lower
/// `backpressure.waiting`, a new or lower lane budget, `budget.total`, `budget.item` or
/// `budget.warn_percent`, a repository taken out of `[merge]` or moved from `direct` to
/// `queue`, a new or stricter `[grades]`, and `[hand_back] parked` set to `cards` or `drop`
/// tighten; the opposite, and `parked = "type"`, is guarded.
/// A lane's `shadow` is free, and so is deleting the retired `[hints]` table.
///
/// It starts at free and weighs the fields it names, so a field it doesn't name would apply at
/// once: `every_policy_field_is_weighed` below names every field of [`PolicyToml`] and its
/// tables, and stops compiling when one is added, until it is weighed here too.
fn classify_policy(a: &PolicyToml, l: &PolicyToml) -> ChangeClass {
    let mut class = ChangeClass::Free;
    let mut tighten = || class = class.max(ChangeClass::Tighten);
    let kinds: BTreeSet<CommandKind> = a.levels.keys().chain(l.levels.keys()).copied().collect();
    for k in kinds {
        let (before, after) = (level_of(a, k), level_of(l, k));
        if after > before {
            return ChangeClass::Guarded;
        }
        if after < before {
            tighten();
        }
    }
    let caps: BTreeSet<CommandKind> = a.caps.keys().chain(l.caps.keys()).copied().collect();
    for k in caps {
        match (a.caps.get(&k), l.caps.get(&k)) {
            (Some(_), None) => return ChangeClass::Guarded,
            (Some(x), Some(y)) if y.per_session > x.per_session => return ChangeClass::Guarded,
            (Some(x), Some(y)) if y.per_session < x.per_session => tighten(),
            (None, Some(_)) => tighten(),
            _ => {}
        }
    }
    let set = |v: &[String]| v.iter().cloned().collect::<BTreeSet<String>>();
    let (da, dl) = (set(&a.deny.repos), set(&l.deny.repos));
    if !dl.is_superset(&da) {
        return ChangeClass::Guarded;
    }
    if dl != da {
        tighten();
    }
    for (x, y) in [
        (&a.away.kinds, &l.away.kinds),
        (&a.away.new_work, &l.away.new_work),
    ] {
        let (x, y): (BTreeSet<_>, BTreeSet<_>) = (x.iter().collect(), y.iter().collect());
        if !y.is_subset(&x) {
            return ChangeClass::Guarded;
        }
        if y != x {
            tighten();
        }
    }
    if l.away.max_hours > a.away.max_hours {
        return ChangeClass::Guarded;
    }
    if l.away.max_hours < a.away.max_hours {
        tighten();
    }
    // Lifting the cap on a local caller's start loosens; putting it back tightens.
    if l.local.start > a.local.start {
        return ChangeClass::Guarded;
    }
    if l.local.start < a.local.start {
        tighten();
    }
    // `[dispatch]` is what lets herdd file `dispatch.next`: adding the table loosens, and
    // removing it tightens (herdd stops filing). Inside it the two keys run in opposite
    // directions for a missing value. `max_workers` is what lets herd start an item by
    // itself, so more is looser and none (0) is the tightest: herd falls back to cards.
    // `max_workers_per_plan` only narrows that, so none (0) is the loosest.
    match (a.dispatch, l.dispatch) {
        (None, Some(_)) => return ChangeClass::Guarded,
        (Some(_), None) => tighten(),
        (None, None) => {}
        (Some(a), Some(l)) => {
            let per_plan = |n: u32| if n == 0 { u32::MAX } else { n };
            for (before, after) in [
                (a.max_workers, l.max_workers),
                (
                    per_plan(a.max_workers_per_plan),
                    per_plan(l.max_workers_per_plan),
                ),
            ] {
                if after > before {
                    return ChangeClass::Guarded;
                }
                if after < before {
                    tighten();
                }
            }
        }
    }
    // `[cleanup]` is what lets herdd close finished sessions and remove their worktrees:
    // adding the table loosens, and removing it tightens. Its rescues are how the owner gets
    // a removed worktree back: keeping them fewer days, or copying fewer of a worktree's
    // ignored files, loosens; more of either tightens.
    match (a.cleanup, l.cleanup) {
        (None, Some(_)) => return ChangeClass::Guarded,
        (Some(_), None) => tighten(),
        (None, None) => {}
        (Some(a), Some(l)) => {
            for (before, after) in [
                (a.rescue_days, l.rescue_days),
                (a.rescue_max_mb, l.rescue_max_mb),
            ] {
                if after < before {
                    return ChangeClass::Guarded;
                }
                if after > before {
                    tighten();
                }
            }
        }
    }
    // `[reviews]` is what lets herdd file `review.start`: adding the table loosens and
    // removing it tightens. More rounds let herd start more reviewers for one item.
    match (a.reviews, l.reviews) {
        (None, Some(_)) => return ChangeClass::Guarded,
        (Some(_), None) => tighten(),
        (None, None) => {}
        (Some(a), Some(l)) => {
            if l.rounds > a.rounds {
                return ChangeClass::Guarded;
            }
            if l.rounds < a.rounds {
                tighten();
            }
        }
    }
    if l.schema != a.schema {
        return ChangeClass::Guarded;
    }
    // A breaker only takes away: a lower count trips it sooner and tightens; a higher one,
    // or `0` (off), waits. So does one switched off; one switched on tightens.
    let on = |b: bool| if b { 1 } else { 0 };
    for (before, after) in [
        (a.breakers.ci_rounds, l.breakers.ci_rounds),
        (a.breakers.no_progress, l.breakers.no_progress),
        (a.breakers.fix_rounds, l.breakers.fix_rounds),
        (
            on(a.breakers.foreign_commits),
            on(l.breakers.foreign_commits),
        ),
        (on(a.breakers.red_base), on(l.breakers.red_base)),
        (on(a.breakers.out_of_scope), on(l.breakers.out_of_scope)),
    ] {
        let (before, after) = (BreakersCfg::reach(before), BreakersCfg::reach(after));
        if after > before {
            return ChangeClass::Guarded;
        }
        if after < before {
            tighten();
        }
    }
    // Backpressure only takes away: a new or lower number holds starts sooner and tightens;
    // a higher one, or taking the table out, waits.
    let reach = |b: Option<BackpressureCfg>| b.map_or(u32::MAX, |b| b.waiting);
    let (before, after) = (reach(a.backpressure), reach(l.backpressure));
    if after > before {
        return ChangeClass::Guarded;
    }
    if after < before {
        tighten();
    }
    // A budget only takes away too: a new or lower lane budget, total or item budget holds
    // sooner, and a lower warning share warns sooner; a higher one, or one taken out, waits.
    let lanes: BTreeSet<&String> = [&a.budget, &l.budget]
        .into_iter()
        .flatten()
        .flat_map(|b| b.lanes.keys())
        .collect();
    let spend = |p: &PolicyToml, lane: &str| {
        p.budget
            .as_ref()
            .and_then(|b| b.lane(lane))
            .map_or(u64::MAX, |u| u.micros())
    };
    let warn = |p: &PolicyToml| p.budget.as_ref().map_or(u32::MAX, |b| b.warn_percent);
    let total = |p: &PolicyToml| {
        p.budget
            .as_ref()
            .and_then(|b| b.total)
            .map_or(u64::MAX, |u| u.micros())
    };
    let item = |p: &PolicyToml| {
        p.budget
            .as_ref()
            .and_then(|b| b.item)
            .map_or(u64::MAX, |u| u.micros())
    };
    for (before, after) in lanes.iter().map(|n| (spend(a, n), spend(l, n))).chain([
        (u64::from(warn(a)), u64::from(warn(l))),
        (total(a), total(l)),
        (item(a), item(l)),
    ]) {
        if after > before {
            return ChangeClass::Guarded;
        }
        if after < before {
            tighten();
        }
    }
    // Another label prefix for a band can read a lower number off the same pull request,
    // so any change waits.
    if l.band_labels != a.band_labels {
        return ChangeClass::Guarded;
    }
    // A hard stop forces items Lit: a new one tightens, one taken out waits.
    let (ha, hl) = (set(&a.hard_stops.paths), set(&l.hard_stops.paths));
    if !hl.is_superset(&ha) {
        return ChangeClass::Guarded;
    }
    if hl != ha {
        tighten();
    }
    // `[merge]`: per repository, nothing < the merge queue < a direct merge. A repository
    // that gets more waits; one that gets less, or is taken out, tightens.
    let repos: BTreeSet<&String> = [
        &a.merge.queue,
        &a.merge.direct,
        &l.merge.queue,
        &l.merge.direct,
    ]
    .into_iter()
    .flatten()
    .collect();
    for r in repos {
        let (before, after) = (a.merge.act(r), l.merge.act(r));
        if after > before {
            return ChangeClass::Guarded;
        }
        if after < before {
            tighten();
        }
    }
    // The grades' bar only takes away: herd demotes a switched lane below it and holds its
    // own merges until the audit is done, and the card it raises when a lane meets the bar
    // changes nothing. So a new bar, fewer runs, a higher pass or audit, and fewer false
    // positives or overrides tighten; the opposite, or taking the table out, waits. More
    // runs wait too: herd would demote a lane later.
    match (a.grades, l.grades) {
        (None, Some(_)) => tighten(),
        (Some(_), None) => return ChangeClass::Guarded,
        (None, None) => {}
        (Some(a), Some(l)) => {
            for (before, after) in [
                (a.runs, l.runs),
                (100 - a.pass, 100 - l.pass),
                (a.false_positives, l.false_positives),
                (a.overrides, l.overrides),
                (u32::MAX - a.audit, u32::MAX - l.audit),
            ] {
                if after > before {
                    return ChangeClass::Guarded;
                }
                if after < before {
                    tighten();
                }
            }
        }
    }
    // `[hand_back]`: `type` lets herd type parked acts after a hand back by itself, so a
    // change to it waits; a change to `cards` or `drop` types nothing by itself and applies
    // at once.
    if l.hand_back != a.hand_back {
        if l.hand_back.parked == crate::files::HandBackParked::Type {
            return ChangeClass::Guarded;
        }
        tighten();
    }
    for c in [classify_lanes(a, l), classify_presets(a, l)] {
        match c {
            ChangeClass::Guarded => return ChangeClass::Guarded,
            c => class = class.max(c),
        }
    }
    class
}

/// Direction in `[presets]`: a preset taken out, a lane taken out of one, a lower light in
/// one (a lane a preset doesn't name is Lit), a length taken out or a shorter `for` tighten,
/// since applying it then does less. A new preset, a new lane in one, a darker light or any
/// other length waits: the owner's click on a preset must do what the owner approved it to do.
fn classify_presets(a: &PolicyToml, l: &PolicyToml) -> ChangeClass {
    use crate::files::PresetLength;
    use herd_protocol::LaneLight;
    let mut class = ChangeClass::Free;
    let names: BTreeSet<&String> = a.presets.0.keys().chain(l.presets.0.keys()).collect();
    for name in names {
        match (a.presets.0.get(name), l.presets.0.get(name)) {
            (None, None) => {}
            (None, Some(_)) => return ChangeClass::Guarded,
            (Some(_), None) => class = ChangeClass::Tighten,
            (Some(x), Some(y)) => {
                let lanes: BTreeSet<&String> = x.lights.keys().chain(y.lights.keys()).collect();
                for lane in lanes {
                    let light = |m: &std::collections::BTreeMap<String, LaneLight>| {
                        m.get(lane).copied().unwrap_or(LaneLight::Lit)
                    };
                    let (before, after) = (light(&x.lights), light(&y.lights));
                    if after > before {
                        return ChangeClass::Guarded;
                    }
                    if after < before {
                        class = ChangeClass::Tighten;
                    }
                }
                match (x.length(), y.length()) {
                    (b, a) if b == a => {}
                    (Some(_), None) => class = ChangeClass::Tighten,
                    (Some(PresetLength::For(b)), Some(PresetLength::For(a))) if a < b => {
                        class = ChangeClass::Tighten
                    }
                    _ => return ChangeClass::Guarded,
                }
            }
        }
    }
    class
}

/// Direction in `[[lane]]`: a kind taken out of a `dim` or `dark` table, a lower level
/// there, fewer `max_hours`, a new or lower band (`max_risk`, `max_complexity`, `max_files`,
/// `max_lines`), the sandbox turned back on and a lane
/// removed from the end of the file tighten. Anything else waits: a new lane, a renamed one,
/// another order, another match (which lane an item is in decides what a switch raises for
/// it, and an item that leaves a lane falls to the next one that matches), a new kind or a
/// higher level in a table, more hours, a higher band or none, and the sandbox turned off.
fn classify_lanes(a: &PolicyToml, l: &PolicyToml) -> ChangeClass {
    if l.lane.len() > a.lane.len() {
        return ChangeClass::Guarded;
    }
    let mut class = if l.lane.len() < a.lane.len() {
        ChangeClass::Tighten
    } else {
        ChangeClass::Free
    };
    for (x, y) in a.lane.iter().zip(&l.lane) {
        if x.name != y.name || x.match_ != y.match_ || y.max_hours > x.max_hours {
            return ChangeClass::Guarded;
        }
        if y.max_hours < x.max_hours {
            class = ChangeClass::Tighten;
        }
        // A start without the sandbox reaches more than one inside it.
        match (x.sandbox, y.sandbox) {
            (true, false) => return ChangeClass::Guarded,
            (false, true) => class = ChangeClass::Tighten,
            _ => {}
        }
        // A schedule taken out, or one that opens on fewer days or at a lighter light with
        // nothing else changed, only opens less.
        match (&x.schedule, &y.schedule) {
            (b, a) if b == a => {}
            (Some(_), None) => class = ChangeClass::Tighten,
            (Some(b), Some(a))
                if a.from == b.from
                    && a.until == b.until
                    && a.timezone == b.timezone
                    && a.light <= b.light
                    && a.days.iter().all(|d| b.days.contains(d)) =>
            {
                class = ChangeClass::Tighten
            }
            _ => return ChangeClass::Guarded,
        }
        for (before, after) in [
            (x.max_risk, y.max_risk),
            (x.max_complexity, y.max_complexity),
            (x.max_files, y.max_files),
            (x.max_lines, y.max_lines),
        ] {
            match (before, after) {
                (Some(_), None) => return ChangeClass::Guarded,
                (Some(b), Some(a)) if a > b => return ChangeClass::Guarded,
                (b, a) if b != a => class = ChangeClass::Tighten,
                _ => {}
            }
        }
        for light in herd_protocol::Light::ALL {
            let (before, after) = (x.table(*light), y.table(*light));
            for (kind, level) in after {
                match before.get(kind) {
                    Some(was) if level <= was => {}
                    _ => return ChangeClass::Guarded,
                }
            }
            if before != after {
                class = ChangeClass::Tighten;
            }
        }
    }
    class
}

#[cfg(test)]
mod policy_fields {
    use crate::files::{
        AwayCfg, BandLabelsCfg, BreakersCfg, BudgetCfg, CapCfg, CleanupCfg, DenyCfg, DispatchCfg,
        GradesCfg, HandBackCfg, HardStopsCfg, LaneCfg, LaneMatch, LocalCfg, MergeCfg, PolicyToml,
        PresetCfg, PresetsCfg, ReviewsCfg, ScheduleCfg,
    };

    /// The guard of [`super::classify_policy`], which starts at free: every field of
    /// `policy.toml` and of each of its tables is named here without `..`, so a new one stops
    /// this compiling. Before naming it here, weigh it in `classify_policy` (or `classify_lanes`,
    /// `classify_presets`): a field it doesn't weigh applies at once when it changes.
    #[test]
    fn every_policy_field_is_weighed() {
        let p = crate::files::parse_policy("schema = 0\n").unwrap();
        let PolicyToml {
            schema: _,
            levels: _,
            away,
            caps,
            deny,
            retired_hints: _,
            local,
            dispatch,
            cleanup,
            hard_stops,
            breakers,
            backpressure,
            budget,
            grades,
            lane,
            presets,
            merge,
            reviews,
            band_labels,
            hand_back,
        } = p;
        let AwayCfg {
            kinds: _,
            new_work: _,
            max_hours: _,
        } = away;
        for CapCfg { per_session: _ } in caps.into_values() {}
        let DenyCfg { repos: _ } = deny;
        let LocalCfg { start: _ } = local;
        if let Some(DispatchCfg {
            max_workers: _,
            max_workers_per_plan: _,
        }) = dispatch
        {}
        if let Some(CleanupCfg {
            rescue_days: _,
            rescue_max_mb: _,
        }) = cleanup
        {}
        let HardStopsCfg { paths: _ } = hard_stops;
        let BreakersCfg {
            ci_rounds: _,
            no_progress: _,
            fix_rounds: _,
            foreign_commits: _,
            red_base: _,
            out_of_scope: _,
        } = breakers;
        if let Some(crate::files::BackpressureCfg { waiting: _ }) = backpressure {}
        if let Some(BudgetCfg {
            warn_percent: _,
            lanes: _,
            total: _,
            item: _,
        }) = budget
        {}
        if let Some(GradesCfg {
            runs: _,
            pass: _,
            false_positives: _,
            overrides: _,
            audit: _,
        }) = grades
        {}
        for LaneCfg {
            name: _,
            match_,
            dim: _,
            dark: _,
            max_hours: _,
            max_risk: _,
            max_complexity: _,
            max_files: _,
            max_lines: _,
            shadow: _,
            sandbox: _,
            schedule,
        } in lane
        {
            let LaneMatch {
                repo: _,
                plan: _,
                kind: _,
                paths: _,
            } = match_;
            if let Some(ScheduleCfg {
                days: _,
                from: _,
                until: _,
                light: _,
                timezone: _,
            }) = schedule
            {}
        }
        let PresetsCfg(presets) = presets;
        for PresetCfg {
            lights: _,
            until: _,
            for_: _,
        } in presets.into_values()
        {}
        let MergeCfg {
            queue: _,
            direct: _,
        } = merge;
        if let Some(ReviewsCfg { rounds: _ }) = reviews {}
        let BandLabelsCfg {
            risk: _,
            complexity: _,
        } = band_labels;
        let HandBackCfg { parked: _ } = hand_back;
    }
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Installs the live `profile/<rel>` as the acknowledged copy: re-hashes the live file,
/// refuses a hash other than `expect_hash` (the file changed since it was acknowledged),
/// then writes `state/acked/<rel>` by temporary file and rename in the same directory.
/// With `expect_hash` = [`ABSENT`] and no live file, removes the acknowledged copy.
pub fn install_acked(home: &Home, rel: &str, expect_hash: &str) -> io::Result<()> {
    stage_acked(home, rel, expect_hash)?.commit()
}

/// An acknowledged copy written next to its place and not yet in it: [`Staged::commit`]
/// puts it in place, dropping it leaves the acknowledged copy as it was. herdd stages
/// before the transaction that records the acknowledgement and commits after it, so a
/// failed transaction installs nothing ("tables are the truth").
#[derive(Debug)]
pub struct Staged {
    /// The temporary file; None for a removal, or once committed.
    tmp: Option<Tmp>,
    target: PathBuf,
    remove: bool,
}

impl Staged {
    /// Renames the staged copy into place (or removes the acknowledged copy). Refused when
    /// the temporary file is no longer the one herdd wrote.
    pub fn commit(mut self) -> io::Result<()> {
        if self.remove {
            return match std::fs::remove_file(&self.target) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let tmp = self
            .tmp
            .take()
            .ok_or_else(|| invalid("nothing staged".to_string()))?;
        let r = tmp
            .check()
            .and_then(|()| std::fs::rename(&tmp.path, &self.target));
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp.path);
        }
        r
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(tmp) = self.tmp.take() {
            let _ = std::fs::remove_file(tmp.path);
        }
    }
}

/// Checks the live `profile/<rel>` as [`install_acked`] does and writes it beside the
/// acknowledged copy, without replacing it.
pub fn stage_acked(home: &Home, rel: &str, expect_hash: &str) -> io::Result<Staged> {
    if !is_profile_file(rel) {
        return Err(invalid(format!("{rel:?} is not a profile file")));
    }
    let live_path = home.profile_dir().join(rel);
    let target = home.acked_dir().join(rel);
    let live = read_opt(&live_path)?;
    let Some(bytes) = live else {
        if expect_hash == ABSENT {
            return Ok(Staged {
                tmp: None,
                target,
                remove: true,
            });
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("profile/{rel} does not exist"),
        ));
    };
    let hash = content_hash(&bytes);
    if hash != expect_hash {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("profile/{rel} changed: its hash is {hash}, not {expect_hash}"),
        ));
    }
    stage_bytes(rel, target, &bytes)
}

/// Stages the owner's edited copy of `profile/<rel>` as its acknowledged copy:
/// `bytes` are written beside `state/acked/<rel>` and put in place by [`Staged::commit`]. The
/// caller has checked the copy ([`check_edit`]); the live file is not read.
pub fn stage_acked_content(home: &Home, rel: &str, bytes: &[u8]) -> io::Result<Staged> {
    if !is_profile_file(rel) {
        return Err(invalid(format!("{rel:?} is not a profile file")));
    }
    stage_bytes(rel, home.acked_dir().join(rel), bytes)
}

/// Writes `bytes` to a private temporary file beside `target`, without replacing it.
fn stage_bytes(rel: &str, target: PathBuf, bytes: &[u8]) -> io::Result<Staged> {
    let dir: PathBuf = target
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| invalid(format!("{rel:?} has no parent")))?;
    create_private_dirs(&dir)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid(format!("{rel:?} has no file name")))?;
    let tmp = Tmp::create(&dir, name, bytes, 0o600)?;
    Ok(Staged {
        tmp: Some(tmp),
        target,
        remove: false,
    })
}

/// 32 hex characters no other process can guess: a name for a temporary file.
pub(crate) fn random_suffix() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let mut out = String::with_capacity(32);
    for round in 0..2u64 {
        // Each RandomState has fresh keys from the process's random seed.
        let mut h = RandomState::new().build_hasher();
        h.write_u64(round);
        h.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
        h.write_u128(nanos);
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// Which file a handle has open: device and inode.
#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(not(unix))]
type FileId = ();

#[cfg(unix)]
fn file_id(m: &std::fs::Metadata) -> FileId {
    use std::os::unix::fs::MetadataExt;
    (m.dev(), m.ino())
}

#[cfg(not(unix))]
fn file_id(_m: &std::fs::Metadata) -> FileId {}

/// A temporary file herdd created itself: a fresh random name in the target's directory,
/// opened only if nothing has that name (O_CREAT with O_EXCL, and O_NOFOLLOW), so a name or
/// link planted there is never followed; the mode is set on the open handle, not by path.
#[derive(Debug)]
struct Tmp {
    path: PathBuf,
    id: FileId,
}

impl Tmp {
    fn create(dir: &Path, stem: &str, bytes: &[u8], mode: u32) -> io::Result<Tmp> {
        let mut last = None;
        for _ in 0..8 {
            let path = dir.join(format!(".{stem}.{}.tmp", random_suffix()));
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
            }
            let mut f = match o.open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    last = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let written = (|| {
                set_handle_mode(&f, mode)?;
                f.write_all(bytes)?;
                f.sync_all()?;
                Ok(file_id(&f.metadata()?))
            })();
            return match written {
                Ok(id) => Ok(Tmp { path, id }),
                Err(e) => {
                    let _ = std::fs::remove_file(&path);
                    Err(e)
                }
            };
        }
        Err(last.unwrap_or_else(|| invalid("no free temporary name".to_string())))
    }

    /// Refuses unless the temporary path is still the regular file herdd wrote (not a link,
    /// not another file put in its place).
    fn check(&self) -> io::Result<()> {
        let m = std::fs::symlink_metadata(&self.path)?;
        if m.file_type().is_file() && file_id(&m) == self.id {
            Ok(())
        } else {
            Err(invalid(format!(
                "{} was replaced after herd wrote it",
                self.path.display()
            )))
        }
    }

    /// Whether `p` names the file herdd wrote.
    fn is_at(&self, p: &Path) -> bool {
        std::fs::symlink_metadata(p)
            .is_ok_and(|m| m.file_type().is_file() && file_id(&m) == self.id)
    }
}

/// The owner's edited copy written beside the live `profile/<rel>` and not yet in its place
/// (the one write herdd makes under `profile/`). [`StagedLive::commit`] puts it
/// over the live file only while that file still has the hash the edit started from, so an
/// agent's later write is never overwritten (it waits for its own acknowledgement).
#[derive(Debug)]
pub struct StagedLive {
    tmp: Option<Tmp>,
    target: PathBuf,
    expect: String,
}

impl StagedLive {
    /// Puts the edited copy in place. `Ok(false)`: the live file changed since the edit
    /// started, and the agent's newer version is left in place.
    ///
    /// The live file is first moved aside, so an agent's write from then on lands at an
    /// empty name. The copy set aside must have the expected hash, else it goes back. The
    /// owner's copy is then linked in only if the name is still empty, so a write that
    /// landed meanwhile stays. A write through a handle opened before the move lands in the
    /// copy set aside; if that copy changed, it goes back over the owner's copy.
    pub fn commit(mut self) -> io::Result<bool> {
        let tmp = self
            .tmp
            .take()
            .ok_or_else(|| invalid("nothing staged".to_string()))?;
        let r = self.swap(&tmp);
        let _ = std::fs::remove_file(&tmp.path);
        r
    }

    fn swap(&self, tmp: &Tmp) -> io::Result<bool> {
        tmp.check()?;
        let dir = self
            .target
            .parent()
            .ok_or_else(|| invalid("the live file has no parent".to_string()))?;
        let name = self
            .target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("the live file has no name".to_string()))?;
        let aside = dir.join(format!(".{name}.{}.aside", random_suffix()));
        match std::fs::rename(&self.target, &aside) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
        let put_back = |aside: &Path| {
            put_back(aside, &self.target);
            let _ = std::fs::remove_file(aside);
        };
        if !self.is_expected(&aside) {
            put_back(&aside);
            return Ok(false);
        }
        if let Err(e) = std::fs::hard_link(&tmp.path, &self.target) {
            put_back(&aside);
            return if e.kind() == io::ErrorKind::AlreadyExists {
                Ok(false)
            } else {
                Err(e)
            };
        }
        if !tmp.is_at(&self.target) {
            if tmp.check().is_ok() {
                // The owner's copy was linked in, and a newer write has replaced it at the
                // live name since: that write wins and waits for its own acknowledgement.
                let _ = std::fs::remove_file(&aside);
                return Ok(false);
            }
            // The temporary path was swapped between the check and the link: take back what
            // was linked (the name only) and restore the agent's version.
            let _ = std::fs::remove_file(&self.target);
            put_back(&aside);
            return Err(invalid(format!(
                "{} was replaced after herd wrote it",
                tmp.path.display()
            )));
        }
        if !self.is_expected(&aside) {
            // A late write into the old file: the agent's version wins over the owner's copy,
            // unless a newer write already replaced the owner's copy.
            if tmp.is_at(&self.target) {
                std::fs::rename(&aside, &self.target)?;
            } else {
                let _ = std::fs::remove_file(&aside);
            }
            return Ok(false);
        }
        let _ = std::fs::remove_file(&aside);
        Ok(true)
    }

    fn is_expected(&self, p: &Path) -> bool {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
            && read_opt(p)
                .ok()
                .flatten()
                .is_some_and(|b| content_hash(&b) == self.expect)
    }
}

/// Puts what was set aside back at `target`, never over a newer write already there: a
/// regular file by hard link, a link by making the same link again (neither replaces).
fn put_back(aside: &Path, target: &Path) {
    let Ok(m) = std::fs::symlink_metadata(aside) else {
        return;
    };
    #[cfg(unix)]
    if m.file_type().is_symlink() {
        if let Ok(to) = std::fs::read_link(aside) {
            let _ = std::os::unix::fs::symlink(to, target);
        }
        return;
    }
    if m.file_type().is_file() {
        let _ = std::fs::hard_link(aside, target);
    } else if std::fs::symlink_metadata(target).is_err() {
        let _ = std::fs::rename(aside, target);
    }
}

impl Drop for StagedLive {
    fn drop(&mut self) {
        if let Some(tmp) = self.tmp.take() {
            let _ = std::fs::remove_file(tmp.path);
        }
    }
}

/// Stages `bytes` as the new live `profile/<rel>`: the live file must exist, have
/// `expect_hash` and stay under `profile/` once links are resolved (a link is written
/// through, so it stays a link). The temporary file sits in the same directory as the
/// resolved file, with its mode.
pub fn stage_live(
    home: &Home,
    rel: &str,
    bytes: &[u8],
    expect_hash: &str,
) -> io::Result<StagedLive> {
    if !is_profile_file(rel) {
        return Err(invalid(format!("{rel:?} is not a profile file")));
    }
    let root = std::fs::canonicalize(home.profile_dir())?;
    let target = std::fs::canonicalize(home.profile_dir().join(rel))?;
    if !target.starts_with(&root) {
        return Err(invalid(format!("profile/{rel} leads outside profile/")));
    }
    let meta = std::fs::metadata(&target)?;
    if !meta.is_file() {
        return Err(invalid(format!("profile/{rel} is not a file")));
    }
    let hash = content_hash(&std::fs::read(&target)?);
    if hash != expect_hash {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("profile/{rel} changed: its hash is {hash}, not {expect_hash}"),
        ));
    }
    let dir = target
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| invalid(format!("{rel:?} has no parent")))?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid(format!("{rel:?} has no file name")))?;
    let tmp = Tmp::create(&dir, &format!("{name}.edit"), bytes, file_mode(&meta))?;
    Ok(StagedLive {
        tmp: Some(tmp),
        target,
        expect: expect_hash.to_string(),
    })
}

/// Writes the owner's new `profile/<rel>`, a file that does not exist yet (the board's
/// `profile.write` of a missing `policy.toml` or `rules.toml`): a private temporary file in the
/// same directory, then a hard link to the name, so a file that appeared meanwhile is never
/// replaced (`AlreadyExists`). The directory must stay under `profile/` once links are
/// resolved. The new file gets the mode of `profile.toml`, or `0600` without one.
pub fn create_live(home: &Home, rel: &str, bytes: &[u8]) -> io::Result<()> {
    if !is_profile_file(rel) {
        return Err(invalid(format!("{rel:?} is not a profile file")));
    }
    let root = std::fs::canonicalize(home.profile_dir())?;
    let target = home.profile_dir().join(rel);
    let parent = target
        .parent()
        .ok_or_else(|| invalid(format!("{rel:?} has no parent")))?;
    let dir = std::fs::canonicalize(parent)?;
    if !dir.starts_with(&root) {
        return Err(invalid(format!("profile/{rel} leads outside profile/")));
    }
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid(format!("{rel:?} has no file name")))?;
    let mode = std::fs::metadata(home.profile_dir().join("profile.toml"))
        .map(|m| file_mode(&m))
        .unwrap_or(0o600);
    let tmp = Tmp::create(&dir, &format!("{name}.new"), bytes, mode)?;
    let r = tmp
        .check()
        .and_then(|()| std::fs::hard_link(&tmp.path, dir.join(name)));
    let _ = std::fs::remove_file(&tmp.path);
    r
}

/// Keeps the agent's version of a file the owner edited under
/// `state/agent-versions/<hex of its hash>`, private, written once: the same content always
/// lands at the same name. Returns the path relative to `HERD_HOME`.
pub fn keep_agent_version(home: &Home, bytes: &[u8]) -> io::Result<String> {
    let hash = content_hash(bytes);
    let hex = hash.trim_start_matches("sha256:");
    let dir = home.agent_versions_dir();
    create_private_dirs(&dir)?;
    let path = dir.join(hex);
    let kept = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
        && read_opt(&path)?.is_some_and(|b| content_hash(&b) == hash);
    if kept {
        return Ok(format!("state/agent-versions/{hex}"));
    }
    let tmp = Tmp::create(&dir, hex, bytes, 0o600)?;
    if let Err(e) = tmp.check().and_then(|()| std::fs::rename(&tmp.path, &path)) {
        let _ = std::fs::remove_file(&tmp.path);
        return Err(e);
    }
    Ok(format!("state/agent-versions/{hex}"))
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn file_mode(_meta: &std::fs::Metadata) -> u32 {
    0o600
}

pub(crate) fn create_private_dirs(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)
}

#[cfg(unix)]
fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_p: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_handle_mode(f: &std::fs::File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    f.set_permissions(std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_handle_mode(_f: &std::fs::File, _mode: u32) -> io::Result<()> {
    Ok(())
}
