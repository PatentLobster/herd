//! The intake (profile.md section 2, `[intake]` and `[linear]`; data.md sections 10b and
//! 10c): issues handed to herd become items of one plan, each with a note its worker reads,
//! and herd tells the tracker what it does with them. Nothing listens for a tracker: herd asks.
//!
//! herd's core names no tracker. It talks to one through the port, [`Tracker`]: list the
//! issues handed to herd, say what became of ones that left the list, post a status line on
//! one. Two adapters sit behind it, each with its own table in the profile and its own loop:
//! [`github`], the open issues with `[intake] label` in a repository under `[forge].owners`,
//! through the forge's `gh` and account; and [`linear`], the issues delegated or assigned to
//! herd's agent user in one Linear team. What Linear also shows on its agent sessions, and the
//! stops people send there, is that adapter's own (see its module).
//!
//! Rules, each with a test (`intake::tests`, `intake::linear::tests`,
//! `crates/herd/tests/a47_issue_intake.rs`, `a34_linear_intake.rs`, `a51_linear_issue_text.rs`,
//! `a61_issue_intake_safety.rs`, `a77_outside_text_stays_outside.rs`):
//!
//! - **Off until switched on** (D15): an adapter whose table names nothing reads, writes and
//!   posts nothing.
//! - **One name per tracker** ([`Intake::source`]): `intake` for GitHub issues, `linear` for
//!   Linear. It is the plan's source kind, the `source` of every event herd writes for the
//!   tracker (data.md R1b), the kind of its notices, and the start of the marks herd keeps on
//!   an item: `<name>_url`, `<name>_lost`, `<name>_closed`, and for GitHub `<name>_ref` and
//!   `<name>_id`.
//! - **Items.** The tracker's plan: herd makes it, or takes a plan of that id with no source,
//!   and reads nothing when another source holds it. Each issue is one item, made once, keyed
//!   by what the adapter gives (`app-12`, `EX-123`), of the table's kind, in the repository
//!   the adapter gives. A key two issues would share is made for neither and told once.
//! - **Text from outside** (D12): the title and body are cleaned in a fixed order
//!   ([`text::clean`]) and the body goes only into the item's note, marked as coming from
//!   outside ([`text::note`]). No part of it sets a lane, a level, a repository, a kind or
//!   anything else herd decides. Nothing of it reaches a pane.
//! - **What herd took stays** (X2): the title and note are the issue's text when herd took
//!   it, and its hash is kept in `extra.<name>_text`. An edit after that changes neither, and
//!   herd says so once per new text. herd takes the text again only when the issue was handed
//!   over again and the item has not started ([`retakes`]): the tracker says so with a newer
//!   [`Ticket::taken_at`] (kept in `extra.<name>_taken_at`), or, when it says no such time,
//!   the issue came back after it left. A note that is gone is written again only from the
//!   text herd took ([`restores`]).
//! - **Text edited after the hand-over** ([`late`]): herd takes no text that changed at or
//!   after the time the issue was handed to herd, since the person who handed it over may not
//!   have read it. No item, nothing of one herd has changes, and one notice per hand-over.
//! - **Refused issues** ([`Ticket::refused`]): no item, nothing changed on one herd has, and
//!   one notice per issue and reason.
//! - **Thin issues.** An issue with no acceptance criteria ([`text::criteria`]) is marked
//!   `extra.intake_thin`, whichever tracker it came from, and herd tells the owner once, in
//!   an `intake` notice: it's a card, not work. `dispatch.next` doesn't start such an item
//!   (herd-exec's readiness); the owner fills the issue in, or starts the item by hand.
//! - **An issue that leaves.** The adapter says why ([`Left`]): herd never deletes the item.
//!   It marks `<name>_lost`, and an item still `todo` it also closes. When the issue comes
//!   back, the mark goes, and an item herd closed for it is `todo` again.
//! - **Status lines**, for a tracker that takes them (its tickets carry an id): three, fixed,
//!   once each: picked up (once the item is work, not a card), the pull request's link, done.
//!   None names a person ([`safe`]). Each post appends `intake.posted`; one that fails is
//!   tried again at the next poll.

pub(crate) mod github;
pub(crate) mod linear;
#[cfg(test)]
mod tests;
pub(crate) mod text;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use herd_protocol::{DoneRule, EventKind, ItemState, SourceKind};
use herd_store::model::{
    EventDraft, Item, ItemFilter, ItemPatch, NewItem, NewPlan, Origin, PlanPatch, Subject,
    TransitionData,
};
use herd_store::Tx;
use serde_json::{json, Map, Value};

use crate::state::{lock, Shared};

/// The kind of the thin-issue notice, whichever tracker the issue came from: the rule is the
/// intake's own, not a tracker's.
const THIN_NOTICE: &str = "intake";

/// The mark of a thin issue on its item, whichever tracker it came from; herd-exec's
/// readiness reads it.
const THIN: &str = "intake_thin";

// ------------------------------------------------------------------ the port

/// One issue handed to herd, as an adapter reads it. The title and body are untrusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ticket {
    /// The issue as people write it: `example-org/app#12`, `EX-123`.
    pub(crate) reference: String,
    /// Where status lines go: the tracker's own id of the issue. None: the tracker takes no
    /// status lines from the port.
    pub(crate) id: Option<String>,
    /// The item key herd gives it: letters, digits, `.`, `_` and `-`, at most 32.
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) url: String,
    /// The repository of its item, `owner/name`, or none.
    pub(crate) repo: Option<String>,
    /// When the issue was last handed to herd, as the tracker says it (GitHub: the newest
    /// time the label was put on). herd takes the issue's text again only when this moves,
    /// and only before the item started. None: the tracker says no such time (Linear), and
    /// herd takes the text again only when the issue comes back after it left ([`retakes`]).
    pub(crate) taken_at: Option<String>,
    /// When the issue's title or body last changed, as the tracker says it (GitHub: the later
    /// of the body's last edit and the title's last rename). None: never, or the tracker says
    /// no such time. herd takes no text that changed at or after `taken_at` ([`late`]).
    pub(crate) edited_at: Option<String>,
    /// Why herd must not take the issue, in words for the owner (GitHub: someone herd doesn't
    /// trust put the label on). herd makes no item for it, changes nothing of one it has, and
    /// says so once.
    pub(crate) refused: Option<String>,
}

/// What became of an issue herd had that left the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Left {
    /// Why, in one word, as `extra.<name>_lost` keeps it: `closed`, `canceled`, `gone`, …
    /// After `gone` herd posts no more status lines.
    pub(crate) reason: &'static str,
    /// The same in words, after the issue's reference: `was closed`.
    pub(crate) words: String,
    /// A pull request likely did it (a closed GitHub issue): an item that has one raises no
    /// notice for it.
    pub(crate) by_pr: bool,
}

/// The intake port: what herd's core asks of a tracker. Blocking; herdd calls it on a thread
/// of its own. Each error is a sentence the owner reads in a notice.
pub(crate) trait Tracker: Send + Sync + 'static {
    /// The open issues handed to herd now, with their text.
    fn list(&self) -> Result<Vec<Ticket>, String>;
    /// What became of issues herd had that left the list, by reference: the ones no longer
    /// handed to herd, each with why. One still handed to herd (the list lagged), or one the
    /// tracker didn't read this time, is not in the answer.
    fn read(&self, references: &[String]) -> Result<Vec<(String, Left)>, String>;
    /// Posts one status line on the issue whose tracker id is `id`.
    fn post(&self, id: &str, text: &str) -> Result<(), String>;
}

/// One tracker as herd's core keeps it: its name, its plan and how its items are made.
#[derive(Clone, Debug)]
pub(crate) struct Intake {
    /// The tracker's name: `intake` (GitHub issues) or `linear`.
    pub(crate) source: SourceKind,
    /// An item's key is its issue's reference (Linear's `EX-123`). Else herd keeps the
    /// reference in `extra.<name>_ref`.
    pub(crate) keyed_by_ref: bool,
    pub(crate) plan: String,
    /// The plan's title when herd makes it.
    pub(crate) title: String,
    /// The plan's `source_ref`: what herd reads it from.
    pub(crate) source_ref: String,
    pub(crate) done_rule: DoneRule,
    /// The forge's host, for a pull request's link in a status line.
    pub(crate) host: String,
    /// How the owner hands herd an issue's new text, after "to hand herd the new text, ":
    /// GitHub's "take the label … off the issue and put it back yourself". Empty: the
    /// tracker has no way.
    pub(crate) retake: String,
}

impl Intake {
    pub(crate) fn name(&self) -> &'static str {
        self.source.as_str()
    }

    /// The key of one of the marks herd keeps on an item: `<name>_<what>`.
    pub(crate) fn mark(&self, what: &str) -> String {
        format!("{}_{what}", self.name())
    }

    /// The reference of the issue an item came from; None for an item no issue of this
    /// tracker made.
    fn reference_of(&self, row: &Item, extra: &Map<String, Value>) -> Option<String> {
        if self.keyed_by_ref {
            extra
                .contains_key(&self.mark("url"))
                .then(|| row.key.clone())
        } else {
            s(extra, &self.mark("ref")).map(str::to_string)
        }
    }
}

// ------------------------------------------------------------------ the loops

/// What herdd keeps for the intake between polls.
pub(crate) struct IntakeState {
    /// Why the last poll of each tracker failed, by its name: one failure makes one notice,
    /// until a poll succeeds.
    failing: Mutex<HashMap<&'static str, String>>,
    /// What the Linear adapter keeps.
    pub(crate) linear: linear::LinearState,
}

impl IntakeState {
    pub(crate) fn new(linear: linear::LinearSetup) -> IntakeState {
        IntakeState {
            failing: Mutex::new(HashMap::new()),
            linear: linear::LinearState::new(linear),
        }
    }
}

/// Runs every adapter while herdd runs.
pub(crate) async fn run(shared: Arc<Shared>) {
    tokio::join!(github::run(shared.clone()), linear::run(shared));
}

/// One round of an adapter: Ok, Err(None) while it is off, or Err(Some(why)); and how long
/// to wait for the next.
pub(crate) type Round = (Result<(), Option<String>>, Duration);

/// Runs one adapter's rounds while herdd runs: one at once, one when an acknowledged profile
/// changes, else one when the last round's wait is over. A round that fails raises a notice of
/// the tracker's kind, once per reason.
pub(crate) async fn keep<F, Fut>(shared: Arc<Shared>, name: &'static str, mut round: F)
where
    F: FnMut(Arc<Shared>) -> Fut,
    Fut: Future<Output = Round>,
{
    let mut profile = shared.profile_tx.subscribe();
    let mut wait = Duration::ZERO;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = profile.changed() => {}
        }
        if shared.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let (outcome, next) = round(shared.clone()).await;
        match outcome {
            Ok(()) | Err(None) => {
                lock(&shared.intake.failing).remove(name);
            }
            Err(Some(why)) => fail(&shared, name, why).await,
        }
        wait = next;
    }
}

/// One notice per failure: again only after a poll succeeded or the reason changed.
async fn fail(shared: &Shared, name: &'static str, why: String) {
    {
        let mut f = lock(&shared.intake.failing);
        if f.get(name) == Some(&why) {
            return;
        }
        f.insert(name, why.clone());
    }
    shared.notice(Subject::none(), name, why).await;
}

/// Runs one blocking call of the tracker on a thread of its own.
async fn blocking<T, F>(tracker: &Arc<dyn Tracker>, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&dyn Tracker) -> Result<T, String> + Send + 'static,
{
    let t = tracker.clone();
    tokio::task::spawn_blocking(move || f(t.as_ref()))
        .await
        .map_err(|e| format!("a call to the tracker was lost: {e}"))?
}

/// The folder of the intake's notes: `state/generated/intake/<plan>/`.
pub(crate) fn notes_dir(generated: &Path, plan: &str) -> PathBuf {
    generated.join("intake").join(plan)
}

/// One poll: the issues, their notes, the store, the issues that left, the status lines.
pub(crate) async fn poll(
    shared: &Arc<Shared>,
    intake: &Intake,
    tracker: Arc<dyn Tracker>,
) -> Result<(), String> {
    let tickets = blocking(&tracker, |t| t.list()).await?;
    // 1. Each issue's text, cleaned, and its note on disk: for an issue herd takes now, never
    //    over what herd took of one before ([`takes`], [`late`]), and a note that is gone only
    //    from the text herd took ([`restores`]).
    let dir = notes_dir(&shared.home.generated_dir(), &intake.plan);
    let mut taken: Vec<Taken> = tickets
        .into_iter()
        .filter(|t| herd_protocol::ids::item_key(&t.key).is_ok())
        .map(|t| Taken::of(t, &dir))
        .collect();
    for t in &mut taken {
        t.note_gone = !t.note_path.exists();
    }
    let plan = intake.plan.clone();
    let rows: BTreeMap<String, Item> = shared
        .store
        .read(move |v| {
            v.items(&ItemFilter {
                plan: Some(plan),
                states: Vec::new(),
            })
        })
        .await
        .map_err(|e| format!("herd could not read its items: {e}"))?
        .into_iter()
        .map(|i| (i.key.clone(), i))
        .collect();
    let notes: Vec<(PathBuf, String)> = taken
        .iter()
        .filter(|t| t.ticket.refused.is_none())
        .filter(|t| {
            let row = rows.get(&t.ticket.key);
            (takes(intake, row, &t.ticket) && !late(&t.ticket))
                || row.is_some_and(|r| restores(intake, r, t))
        })
        .map(|t| (t.note_path.clone(), t.note.clone()))
        .collect();
    tokio::task::spawn_blocking(move || write_notes(&notes))
        .await
        .map_err(|e| format!("herd could not write the intake's notes: {e}"))?
        .map_err(|e| format!("herd could not write the intake's notes: {e}"))?;
    // 2. Issues into items.
    let i2 = intake.clone();
    let applied = shared
        .store
        .write(Origin::herdd(), move |tx| apply(tx, &i2, &taken))
        .await
        .map_err(|e: herd_store::Error| format!("herd could not store the issues: {e}"))?;
    if let Some(c) = applied.conflict {
        return Err(c);
    }
    for (key, text) in applied.clashes {
        let once = format!("{}-clash:{key}", intake.name());
        shared.notice_once(&once, intake.name(), text).await;
    }
    // 3. Issues that left the list.
    if !applied.missing.is_empty() {
        let refs: Vec<String> = applied
            .missing
            .iter()
            .map(|m| m.reference.clone())
            .collect();
        let left = blocking(&tracker, move |t| t.read(&refs)).await?;
        let lost: Vec<(Missing, Left)> = applied
            .missing
            .into_iter()
            .filter_map(|m| {
                let l = left.iter().find(|(r, _)| *r == m.reference)?.1.clone();
                Some((m, l))
            })
            .collect();
        if !lost.is_empty() {
            let i3 = intake.clone();
            shared
                .store
                .write(Origin::herdd(), move |tx| lose(tx, &i3, &lost))
                .await
                .map_err(|e: herd_store::Error| format!("herd could not store the issues: {e}"))?;
        }
    }
    // 4. The status lines.
    post_lines(shared, intake, &tracker).await
}

// ------------------------------------------------------------------ the store

/// One issue as herd keeps it: the ticket, its cleaned text and its note.
#[derive(Clone, Debug)]
pub(crate) struct Taken {
    pub(crate) ticket: Ticket,
    pub(crate) read: text::Read,
    pub(crate) note_path: PathBuf,
    pub(crate) note: String,
    /// The note file was not there when the poll began.
    pub(crate) note_gone: bool,
}

impl Taken {
    pub(crate) fn of(ticket: Ticket, dir: &Path) -> Taken {
        let read = text::Read::of(&ticket.title, &ticket.body);
        let note = text::note(&ticket.reference, &ticket.url, &read);
        Taken {
            note_path: dir.join(format!("{}.md", ticket.key)),
            ticket,
            read,
            note,
            note_gone: false,
        }
    }
}

/// Writes each note whose text changed, through a temporary file renamed over it.
fn write_notes(notes: &[(PathBuf, String)]) -> std::io::Result<()> {
    for (path, text) in notes {
        if std::fs::read_to_string(path).ok().as_deref() == Some(text.as_str()) {
            continue;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("md.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

/// An item whose issue left the list: herd asks the tracker what became of it.
#[derive(Clone, Debug)]
pub(crate) struct Missing {
    pub(crate) item: String,
    pub(crate) reference: String,
}

#[derive(Debug, Default)]
pub(crate) struct Applied {
    /// Why herd took nothing (another source holds the plan).
    pub(crate) conflict: Option<String>,
    pub(crate) missing: Vec<Missing>,
    /// A key two issues would share: the key, and what herd tells the owner once.
    pub(crate) clashes: Vec<(String, String)>,
}

fn extra_of(item: &Item) -> Map<String, Value> {
    match item.extra.to_value() {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn s<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Value::as_str)
}

fn subject(item: &Item) -> Subject {
    Subject {
        plan: Some(item.plan_id.clone()),
        item: Some(item.id.clone()),
        session: None,
    }
}

fn notice(tx: &mut Tx<'_>, kind: &str, subject: Subject, text: String) -> herd_store::Result<()> {
    tx.append_event(
        EventDraft::new(EventKind::NoticeRaised)
            .subject(subject)
            .field("kind", kind)
            .field("text", text),
    )
    .map(drop)
}

/// The thin-issue notice: kind `intake`, with `thin` and the issue's `url`, so the board can
/// open the issue and start the item from the card.
fn thin_notice(
    tx: &mut Tx<'_>,
    subject: Subject,
    text: String,
    url: &str,
) -> herd_store::Result<()> {
    tx.append_event(
        EventDraft::new(EventKind::NoticeRaised)
            .subject(subject)
            .field("kind", THIN_NOTICE)
            .field("text", text)
            .field("thin", true)
            .field("url", url),
    )
    .map(drop)
}

fn thin_text(intake: &Intake, reference: &str, item: &str) -> String {
    let then = if intake.retake.is_empty() {
        String::new()
    } else {
        format!(", then {}", intake.retake)
    };
    format!(
        "{reference} lists no acceptance criteria, so herd won't start {item} by itself: add a \
         \"Done when\" section or a checklist to the issue{then}, or start the item yourself \
         (Start it anyway on the board, or herd spawn {item})"
    )
}

/// Whether herd takes an issue's text again for the item it has of it: only before the item
/// started (an item herd closed because its issue left had not), and only when the issue was
/// handed over again since herd took it. The tracker says so with a newer hand-over time; a
/// tracker that says no such time (Linear) hands it over again when the issue comes back
/// after it left (`extra.<name>_lost`).
pub(crate) fn retakes(intake: &Intake, row: &Item, extra: &Map<String, Value>, t: &Ticket) -> bool {
    let closed_by_herd = row.state == ItemState::Closed
        && extra.get(&intake.mark("closed")) == Some(&Value::Bool(true));
    let unstarted = row.started_at.is_none() && (row.state == ItemState::Todo || closed_by_herd);
    unstarted
        && match &t.taken_at {
            None => extra.contains_key(&intake.mark("lost")),
            Some(at) => s(extra, &intake.mark("taken_at")) != Some(at.as_str()),
        }
}

/// Whether herd takes the issue's text at this poll, unless it is [`late`]: for a new item
/// (`row` None); for an item made by hand with the issue's key, which a tracker keyed by
/// reference takes as the issue's now; and when it [`retakes`]. Never for an item of another
/// issue.
pub(crate) fn takes(intake: &Intake, row: Option<&Item>, t: &Ticket) -> bool {
    let Some(row) = row else {
        return true;
    };
    let extra = extra_of(row);
    match intake.reference_of(row, &extra) {
        None => intake.keyed_by_ref,
        Some(r) => r == t.reference && retakes(intake, row, &extra, t),
    }
}

/// The issue's text changed at or after the time it was handed to herd, so the person who
/// handed it over may not have read it: herd takes none of it. A time herd can't read counts
/// as late; a tracker that says no hand-over time or no edit time has none.
pub(crate) fn late(t: &Ticket) -> bool {
    let (Some(at), Some(edited)) = (&t.taken_at, &t.edited_at) else {
        return false;
    };
    match (herd_protocol::parse_ms(at), herd_protocol::parse_ms(edited)) {
        (Ok(at), Ok(edited)) => edited >= at,
        _ => true,
    }
}

/// Whether herd writes the note of the issue's own item again because the file is gone: only
/// from the text herd took, whose hash it keeps in `extra.<name>_text` (an item from before
/// herd kept one takes the text it has now, as [`apply`] does). Other text raises a notice
/// instead.
pub(crate) fn restores(intake: &Intake, row: &Item, t: &Taken) -> bool {
    let extra = extra_of(row);
    t.note_gone
        && intake.reference_of(row, &extra).as_deref() == Some(t.ticket.reference.as_str())
        && s(&extra, &intake.mark("text")).is_none_or(|h| h == text_hash(&t.note))
}

/// The hash herd keeps of the text it took (`extra.<name>_text`): of the note, which holds
/// the title and body as cleaned.
fn text_hash(note: &str) -> String {
    herd_profile::ack::content_hash(note.as_bytes())
        .chars()
        .take(16)
        .collect()
}

/// A notice raised once ever for `key`: the store counts it in the same transaction.
fn notice_once(
    tx: &mut Tx<'_>,
    key: &str,
    kind: &str,
    subject: Subject,
    text: String,
) -> herd_store::Result<()> {
    if tx.counter_latest(key)?.is_some() {
        return Ok(());
    }
    let now = tx.now();
    tx.count(key, now)?;
    notice(tx, kind, subject, text)
}

fn changed_text(intake: &Intake, reference: &str, row: &Item) -> String {
    let started =
        row.started_at.is_some() || !matches!(row.state, ItemState::Todo | ItemState::Closed);
    if started || intake.retake.is_empty() {
        format!(
            "{reference} changed after herd took it. {} has started, so its title and note stay \
             as herd took them: its worker reads nothing of the change",
            row.id
        )
    } else {
        format!(
            "{reference} changed after herd took it. herd keeps the title and note it took for \
             {}; to hand herd the new text, {}",
            row.id, intake.retake
        )
    }
}

fn gone_text(intake: &Intake, reference: &str, row: &Item) -> String {
    let started =
        row.started_at.is_some() || !matches!(row.state, ItemState::Todo | ItemState::Closed);
    let what = format!(
        "The note of {} is gone, and {reference} changed after herd took it, so herd does not \
         write the note again from the new text",
        row.id
    );
    if started || intake.retake.is_empty() {
        format!(
            "{what}. {} reads no note until you put the issue's text back as herd took it, or \
             close the item",
            row.id
        )
    } else {
        format!("{what}; to hand herd the new text, {}", intake.retake)
    }
}

fn late_text(intake: &Intake, reference: &str, row: Option<&Item>) -> String {
    let what = match row {
        None => format!("herd did not take {reference}"),
        Some(r) => format!("herd did not take the new text of {reference} for {}", r.id),
    };
    let then = if intake.retake.is_empty() {
        String::new()
    } else {
        format!(". To hand it over as it is now, {}", intake.retake)
    };
    format!(
        "{what}: it was edited after it was handed to herd, and herd takes only the text that \
         was there then{then}"
    )
}

/// The plan, and one item per issue, in one transaction (data.md sections 10b and 10c).
pub(crate) fn apply(
    tx: &mut Tx<'_>,
    intake: &Intake,
    taken: &[Taken],
) -> herd_store::Result<Applied> {
    let name = intake.name();
    tx.annotate("source", name);
    let mut out = Applied::default();
    let (ref_k, url_k, id_k) = (intake.mark("ref"), intake.mark("url"), intake.mark("id"));
    let (lost_k, closed_k) = (intake.mark("lost"), intake.mark("closed"));
    let import = || {
        EventDraft::new(EventKind::PlanImported).field(
            "import",
            json!({"plan": intake.plan, "source_kind": name, "source_ref": intake.source_ref}),
        )
    };
    match tx.plan(&intake.plan)? {
        None => {
            tx.create_plan(
                NewPlan {
                    id: intake.plan.clone(),
                    title: intake.title.clone(),
                    source_kind: intake.source,
                    source_ref: Some(intake.source_ref.clone()),
                    planner_session_id: None,
                },
                import(),
            )?;
        }
        Some(p) if p.source_kind == name => {
            if p.source_ref.as_deref() != Some(intake.source_ref.as_str()) {
                let patch = PlanPatch {
                    source_ref: Some(Some(intake.source_ref.clone())),
                    ..PlanPatch::default()
                };
                tx.update_plan(&p.id, patch, import())?;
            }
        }
        Some(p) if p.source_kind == SourceKind::None.as_str() && p.id != "adhoc" => {
            let patch = PlanPatch {
                source_kind: Some(intake.source),
                source_ref: Some(Some(intake.source_ref.clone())),
                ..PlanPatch::default()
            };
            tx.update_plan(&p.id, patch, import())?;
        }
        Some(p) => {
            out.conflict = Some(format!(
                "herd takes no issues: plan {} comes from another source ({}); set [{name}] plan to another id",
                p.id, p.source_kind
            ));
            return Ok(out);
        }
    }
    let rows: BTreeMap<String, Item> = tx
        .items(&ItemFilter {
            plan: Some(intake.plan.clone()),
            states: Vec::new(),
        })?
        .into_iter()
        .map(|i| (i.key.clone(), i))
        .collect();
    // A key two issues of this list share is made for neither.
    let mut by_key: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for t in taken.iter().filter(|t| t.ticket.refused.is_none()) {
        by_key
            .entry(t.ticket.key.as_str())
            .or_default()
            .insert(t.ticket.reference.as_str());
    }
    let (mut seen, mut handled) = (BTreeSet::new(), BTreeSet::new());
    for t in taken {
        let (key, reference) = (&t.ticket.key, &t.ticket.reference);
        // An issue listed twice (a page that moved under the tracker's paging) counts once.
        if !handled.insert(reference.as_str()) {
            continue;
        }
        let id = format!("{}/{key}", intake.plan);
        if let Some(why) = &t.ticket.refused {
            // Not herd's to take: no item, and nothing of one herd has changes.
            let row = rows.get(key).filter(|r| {
                intake.reference_of(r, &extra_of(r)).as_deref() == Some(reference.as_str())
            });
            if let Some(r) = row {
                seen.insert(r.key.clone());
            }
            let once = format!("{name}-refused:{reference}:{}", text_hash(why));
            let subject = row.map(subject).unwrap_or_else(Subject::none);
            notice_once(tx, &once, name, subject, why.clone())?;
            continue;
        }
        // Whose the key is: with keys that are references, an item of that key is this
        // issue's, made by herd or by hand; else the item herd made for its reference.
        let owner_of_key = rows.get(key).and_then(|r| {
            if intake.keyed_by_ref {
                Some(r.key.clone())
            } else {
                s(&extra_of(r), &ref_k).map(str::to_string)
            }
        });
        let shared_key = by_key.get(key.as_str()).is_some_and(|r| r.len() > 1);
        let taken_key = rows.contains_key(key) && owner_of_key.as_deref() != Some(reference);
        if shared_key || taken_key {
            out.clashes.push((
                key.clone(),
                format!(
                    "herd took no item for {reference}: its key {key} belongs to another issue \
                     or item of plan {}",
                    intake.plan
                ),
            ));
            if !taken_key {
                seen.insert(key.clone());
            }
            continue;
        }
        seen.insert(key.clone());
        let note_path = t.note_path.to_string_lossy().into_owned();
        let thin = t.read.thin();
        let (taken_k, text_k) = (intake.mark("taken_at"), intake.mark("text"));
        let hash = text_hash(&t.note);
        let late_once = format!(
            "{name}-late:{reference}:{}",
            t.ticket.taken_at.as_deref().unwrap_or("")
        );
        let Some(row) = rows.get(key) else {
            if late(&t.ticket) {
                let text = late_text(intake, reference, None);
                notice_once(tx, &late_once, name, Subject::none(), text)?;
                continue;
            }
            let mut new = NewItem::new(intake.plan.clone(), key.clone(), intake.done_rule);
            new.title = t.read.title.clone();
            new.repo = t.ticket.repo.clone();
            new.ticket = Some(key.clone());
            new.note_path = Some(note_path);
            if !intake.keyed_by_ref {
                new.extra.insert(ref_k.clone(), json!(reference));
            }
            new.extra.insert(url_k.clone(), json!(t.ticket.url));
            if let Some(tid) = &t.ticket.id {
                new.extra.insert(id_k.clone(), json!(tid));
            }
            if let Some(at) = &t.ticket.taken_at {
                new.extra.insert(taken_k.clone(), json!(at));
            }
            new.extra.insert(text_k.clone(), json!(hash));
            if thin {
                new.extra.insert(THIN.into(), json!(true));
            }
            let item = tx.create_item(new)?;
            if thin {
                thin_notice(
                    tx,
                    subject(&item),
                    thin_text(intake, reference, &id),
                    &t.ticket.url,
                )?;
            }
            continue;
        };
        let extra = extra_of(row);
        // What herd took stays, unless the issue was handed over again before the item
        // started, or a hand-made item is taken as the issue's now. Text edited after the
        // hand-over is not taken, and nothing of the item changes.
        let retake = takes(intake, Some(row), &t.ticket);
        if retake && late(&t.ticket) {
            let text = late_text(intake, reference, Some(row));
            notice_once(tx, &late_once, name, subject(row), text)?;
            continue;
        }
        let mut patch = ItemPatch::default();
        if retake {
            if row.title != t.read.title {
                patch.title = Some(t.read.title.clone());
            }
            if let Some(at) = &t.ticket.taken_at {
                if s(&extra, &taken_k) != Some(at.as_str()) {
                    patch.extra.insert(taken_k.clone(), json!(at));
                }
            }
            if s(&extra, &text_k) != Some(hash.as_str()) {
                patch.extra.insert(text_k.clone(), json!(hash));
            }
        } else {
            match s(&extra, &text_k) {
                // An item herd took before it kept a hash: what it has now is what it took.
                None => {
                    patch.extra.insert(text_k.clone(), json!(hash));
                }
                Some(h)
                    if h != hash && !matches!(row.state, ItemState::Done | ItemState::Closed) =>
                {
                    // A note that is gone is not written from the new text ([`restores`]).
                    let (once, text) = if t.note_gone {
                        (
                            format!("{name}-gone:{}:{hash}", row.id),
                            gone_text(intake, reference, row),
                        )
                    } else {
                        (
                            format!("{name}-changed:{}:{hash}", row.id),
                            changed_text(intake, reference, row),
                        )
                    };
                    notice_once(tx, &once, name, subject(row), text)?;
                }
                Some(_) => {}
            }
        }
        if row.ticket.as_deref() != Some(key.as_str()) {
            patch.ticket = Some(Some(key.clone()));
        }
        if row.note_path.as_deref() != Some(note_path.as_str()) {
            patch.note_path = Some(Some(note_path));
        }
        let mut keep = vec![(&url_k, &t.ticket.url)];
        if let Some(tid) = &t.ticket.id {
            keep.push((&id_k, tid));
        }
        for (k, v) in keep {
            if s(&extra, k) != Some(v.as_str()) {
                patch.extra.insert(k.clone(), json!(v));
            }
        }
        let was_thin = extra.get(THIN) == Some(&Value::Bool(true));
        let thin = if retake { thin } else { was_thin };
        if thin && !was_thin {
            patch.extra.insert(THIN.into(), json!(true));
        } else if !thin && was_thin {
            patch.extra.insert(THIN.into(), Value::Null);
        }
        let reopen =
            row.state == ItemState::Closed && extra.get(&closed_k) == Some(&Value::Bool(true));
        for k in [&lost_k, &closed_k] {
            if extra.contains_key(k) {
                patch.extra.insert(k.clone(), Value::Null);
            }
        }
        tx.set_item(&row.id, patch)?;
        if reopen {
            tx.transition_item(
                &row.id,
                ItemState::Todo,
                "issue handed to herd again",
                TransitionData::default(),
            )?;
        }
        if thin && !was_thin && matches!(row.state, ItemState::Todo) {
            thin_notice(
                tx,
                subject(row),
                thin_text(intake, reference, &row.id),
                &t.ticket.url,
            )?;
        }
    }
    for row in rows.values() {
        let extra = extra_of(row);
        if seen.contains(&row.key)
            || matches!(row.state, ItemState::Done | ItemState::Closed)
            || extra.contains_key(&lost_k)
        {
            continue;
        }
        if let Some(reference) = intake.reference_of(row, &extra) {
            out.missing.push(Missing {
                item: row.id.clone(),
                reference,
            });
        }
    }
    Ok(out)
}

/// Marks the items whose issue left, closes the ones that had not started, with a notice each.
/// An issue a pull request likely ended ([`Left::by_pr`]) says nothing while its item has one:
/// the forge tells the rest.
pub(crate) fn lose(
    tx: &mut Tx<'_>,
    intake: &Intake,
    lost: &[(Missing, Left)],
) -> herd_store::Result<()> {
    let name = intake.name();
    tx.annotate("source", name);
    for (m, left) in lost {
        let Some(row) = tx.item(&m.item)? else {
            continue;
        };
        let todo = row.state == ItemState::Todo;
        let mut patch = ItemPatch::default();
        patch.extra.insert(intake.mark("lost"), json!(left.reason));
        if todo {
            patch.extra.insert(intake.mark("closed"), json!(true));
        }
        tx.set_item(&row.id, patch)?;
        let text = if todo {
            tx.transition_item(
                &row.id,
                ItemState::Closed,
                &format!("issue {}", left.reason.replace('_', " ")),
                TransitionData::default(),
            )?;
            format!(
                "{} {}, so herd closed {}, which had not started",
                m.reference, left.words, row.id
            )
        } else if left.by_pr && row.pr_number.is_some() {
            continue;
        } else {
            format!(
                "{} {}. {} is {}; its work goes on until you stop or close it",
                m.reference, left.words, row.id, row.state
            )
        };
        notice(tx, name, subject(&row), text)?;
    }
    Ok(())
}

// ------------------------------------------------------------------ status lines

/// One of the three status lines herd posts back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// The item is work: herd picked the issue up.
    Picked,
    /// The item's pull request.
    Pr(String),
    /// The item is done.
    Done,
}

impl Line {
    /// The counter that says herd posted this line for `item`.
    fn counter(&self, item: &Item) -> String {
        match self {
            Line::Picked => format!("intake-picked:{}", item.id),
            Line::Pr(_) => format!(
                "intake-pr:{}:{}",
                item.id,
                item.pr_number.unwrap_or_default()
            ),
            Line::Done => format!("intake-done:{}", item.id),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Line::Picked => "picked",
            Line::Pr(_) => "pr",
            Line::Done => "done",
        }
    }

    /// The text, short and fixed.
    pub(crate) fn text(&self, item: &str) -> String {
        match self {
            Line::Picked => format!("herd picked this up as item `{item}`."),
            Line::Pr(url) => format!("Pull request: {url}"),
            Line::Done => format!("Done: item `{item}` is done."),
        }
    }
}

/// A status line never names a person (D9, `review.never_mention`): no at sign at all.
pub(crate) fn safe(text: &str) -> bool {
    !text
        .chars()
        .any(|c| matches!(c, '@' | '\u{FF20}' | '\u{FE6B}'))
}

/// A pull request's page, when the host is a plain host name.
fn pr_url(host: &str, repo: &str, number: i64) -> Option<String> {
    let ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
    (ok && herd_protocol::ids::repo(repo).is_ok())
        .then(|| format!("https://{host}/{repo}/pull/{number}"))
}

/// The lines due for one item, in order: picked up once it is work (not thin, or started),
/// its pull request, done. A closed item gets none, and neither does one whose issue is gone.
pub(crate) fn due(item: &Item, intake: &Intake) -> Vec<Line> {
    let extra = extra_of(item);
    if item.state == ItemState::Closed || s(&extra, &intake.mark("lost")) == Some("gone") {
        return Vec::new();
    }
    let thin = extra.get(THIN) == Some(&Value::Bool(true));
    let mut out = Vec::new();
    if !thin || item.started_at.is_some() || item.state != ItemState::Todo {
        out.push(Line::Picked);
        if let (Some(repo), Some(n)) = (&item.repo, item.pr_number) {
            if let Some(url) = pr_url(&intake.host, repo, n) {
                out.push(Line::Pr(url));
            }
        }
        if item.state == ItemState::Done {
            out.push(Line::Done);
        }
    }
    out
}

async fn post_lines(
    shared: &Arc<Shared>,
    intake: &Intake,
    tracker: &Arc<dyn Tracker>,
) -> Result<(), String> {
    let i2 = intake.clone();
    let todo: Vec<(Item, String, String, Vec<Line>)> = shared
        .store
        .read(move |v| {
            let mut out = Vec::new();
            let (ref_k, id_k) = (i2.mark("ref"), i2.mark("id"));
            for item in v.items(&ItemFilter {
                plan: Some(i2.plan.clone()),
                states: Vec::new(),
            })? {
                let extra = extra_of(&item);
                let Some(id) = s(&extra, &id_k).map(str::to_string) else {
                    continue;
                };
                let reference = s(&extra, &ref_k).unwrap_or(&item.key).to_string();
                let mut lines = Vec::new();
                for l in due(&item, &i2) {
                    if v.counter_latest(&l.counter(&item))?.is_none() {
                        lines.push(l);
                    }
                }
                if !lines.is_empty() {
                    out.push((item, id, reference, lines));
                }
            }
            Ok::<_, herd_store::Error>(out)
        })
        .await
        .map_err(|e| format!("herd could not read its items: {e}"))?;
    // One issue that refuses a line holds back only its own item's lines.
    let mut first_err = None;
    'items: for (item, id, reference, lines) in todo {
        for line in lines {
            let text = line.text(&item.id);
            if !safe(&text) {
                first_err.get_or_insert(format!(
                    "herd posted nothing on {}: its status line would name someone",
                    item.id
                ));
                continue 'items;
            }
            let id2 = id.clone();
            if let Err(e) = blocking(tracker, move |t| t.post(&id2, &text)).await {
                first_err.get_or_insert(format!(
                    "herd could not post on the issue of {}: {e}",
                    item.id
                ));
                continue 'items;
            }
            let (counter, name, source) = (line.counter(&item), line.name(), intake.name());
            let (subject, reference) = (subject(&item), reference.clone());
            let pr = item.pr_number.filter(|_| matches!(line, Line::Pr(_)));
            shared
                .store
                .write(Origin::herdd(), move |tx| {
                    tx.annotate("source", source);
                    let now = tx.now();
                    tx.count(&counter, now)?;
                    let mut e = EventDraft::new(EventKind::IntakePosted)
                        .subject(subject)
                        .field("issue", reference)
                        .field("line", name);
                    if let Some(n) = pr {
                        e = e.field("pr", n);
                    }
                    tx.append_event(e)?;
                    Ok::<(), herd_store::Error>(())
                })
                .await
                .map_err(|e| format!("herd could not record a status line: {e}"))?;
        }
    }
    first_err.map_or(Ok(()), Err)
}
