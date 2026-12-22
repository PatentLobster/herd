//! The decision right before herd acts, on every path that acts and on the fake herdr: a
//! typing act (`nudge.continue`), `session.close`, `session.start` and `dispatch.next`.
//!
//! One table: who approved the stored command (herd by itself at `auto`, or the owner with a
//! click) against the level it has now, for each thing that takes a level down between the
//! filing and the act: an away window that ended, a lane's switch that was revoked, a hold
//! put on the item, a level lowered in `policy.toml`, a pause, and for `dispatch.next` its
//! two ceilings. What herd approved by itself must not act once its level is below `auto`;
//! what the owner clicked still runs at `click`. The pure rule has its own table in
//! herd-profile (`tests/intent.rs`); this one proves that every path asks it.

mod common;

use std::time::Duration;

use common::*;
use herd_profile::files::{parse_policy, DispatchCfg};
use herd_profile::policy::{DecidedAs, LEVEL_FELL};
use herd_protocol::act::{CheckCaller, PR_MERGED};
use herd_protocol::{
    ActorKind, Channel, CommandKind, CommandStatus, DoneRule, EventKind, GrantOrigin, IncidentKind,
    ItemState, Level, Light, Role,
};
use herd_store::model::{
    Command, Decided, EventDraft, HoldSource, IncidentSource, ItemPatch, NewCommand, NewGrant,
    NewItem, NewPlan, NewSession, Origin, Redecision, SessionPatch, Subject, TransitionData,
};
use serde_json::{json, Map, Value};

use CommandKind as K;

/// Every kind at `click` in the file, a worker limit that lets herd start items by itself,
/// and one lane whose dark light runs the four kinds on their own.
const POLICY: &str = r#"schema = 0

[levels]
"nudge.continue" = "click"
"session.close" = "click"
"session.start" = "click"
"dispatch.next" = "click"

[dispatch]
max_workers = 4

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto", "session.close" = "auto", "session.start" = "auto", "dispatch.next" = "auto" }
max_hours = 8
"#;

const DOCS: &str = "example-org/docs";

/// A path that acts, by the kind that takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    /// `acts.rs`: a typing act.
    Act,
    /// `close.rs`.
    Close,
    /// `start.rs`, as a planner's `session.start`.
    Start,
    /// `start.rs`, as herdd's `dispatch.next`.
    Dispatch,
}

const PATHS: [Path; 4] = [Path::Act, Path::Close, Path::Start, Path::Dispatch];

impl Path {
    fn kind(self) -> CommandKind {
        match self {
            Path::Act => K::NudgeContinue,
            Path::Close => K::SessionClose,
            Path::Start => K::SessionStart,
            Path::Dispatch => K::DispatchNext,
        }
    }
    /// The item the command is about: the lane's switch and a hold reach it through this.
    fn item(self) -> &'static str {
        match self {
            Path::Act | Path::Close => "demo/a",
            Path::Start => "demo/s",
            Path::Dispatch => "demo/b",
        }
    }
}

/// What takes the level down between the filing and the act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// An away window raised the kind; it ended.
    AwayEnded,
    /// The lane's switch raised the kind; the owner revoked it.
    SwitchRevoked,
    /// The lane's switch raised the kind; a hold forced the item Lit.
    HoldAdded,
    /// `policy.toml` said `auto`; it says this now.
    Lowered(Level),
    /// The owner paused herd.
    Paused,
    /// `dispatch.next` only: `max_workers` was taken out.
    NoWorkerLimit,
    /// `dispatch.next` only: the item changed, so no watched merge leads to it any more.
    NotLed,
    /// The acknowledgement of `policy.toml` no longer checks out (profile.md section 9).
    Untrusted,
}

struct World {
    f: Fx,
    planner: String,
    incident: i64,
    n: u32,
}

async fn world() -> World {
    let f = fx().await;
    f.set_profile(|p| {
        p.acked = true;
        p.policy = Some(parse_policy(POLICY).expect("the policy parses"));
        p.policy_trusted = true;
    });
    let sid = f.session.id.clone();
    let (planner, incident) = f
        .store
        .write(Origin::herdd(), move |tx| {
            tx.set_pause(false, None)?;
            tx.create_plan(
                NewPlan::new("demo", "Demo"),
                EventDraft::new(EventKind::PlanRegistered),
            )?;
            let item = |key: &str, deps: &[&str]| {
                let mut new = NewItem::new("demo", key, DoneRule::Manual);
                new.repo = Some(DOCS.into());
                new.depends_on = deps.iter().map(|d| format!("demo/{d}")).collect();
                new
            };
            // The worker's item, which it runs and has stopped on.
            tx.create_item(item("a", &[]))?;
            tx.update_session(
                &sid,
                SessionPatch {
                    item_id: Some(Some("demo/a".into())),
                    plan_id: Some(Some("demo".into())),
                    ..SessionPatch::default()
                },
                "test",
            )?;
            tx.start_item_run(&sid, None)?;
            let incident = tx
                .open_incident(
                    IncidentKind::SessionIdleStuck,
                    &format!("session:{sid}"),
                    "1",
                    Subject::session(&sid),
                    IncidentSource::Herd,
                )?
                .expect("the incident opens")
                .id;
            // An item a planner starts, and one a merge herd watched led to.
            tx.create_item(item("s", &[]))?;
            tx.create_item(item("root", &[]))?;
            tx.create_item(item("b", &["root"]))?;
            tx.transition_item(
                "demo/root",
                ItemState::Done,
                PR_MERGED,
                TransitionData::default(),
            )?;
            let planner = tx.create_session(NewSession::new("claude", Some(Role::Planner)))?;
            tx.set_planner("demo", Some(&planner.id))?;
            Ok::<_, herd_store::Error>((planner.id, incident))
        })
        .await
        .unwrap();
    World {
        f,
        planner,
        incident,
        n: 0,
    }
}

impl World {
    fn caller(&self, path: Path) -> (CheckCaller, Origin) {
        match path {
            Path::Start => (
                CheckCaller {
                    actor: ActorKind::Session,
                    session: Some(self.planner.clone()),
                    role: Some(Role::Planner),
                    owner_web: false,
                    rule: None,
                },
                Origin::session(self.planner.clone(), Channel::Socket),
            ),
            _ => (
                CheckCaller {
                    actor: ActorKind::Herdd,
                    session: None,
                    role: None,
                    owner_web: false,
                    rule: None,
                },
                Origin::herdd(),
            ),
        }
    }

    fn params(&self, path: Path) -> Map<String, Value> {
        let sid = self.f.session.id.clone();
        let v = match path {
            Path::Act => json!({"session": sid, "incident": self.incident}),
            Path::Close => json!({"session": sid}),
            Path::Start => json!({"role": "worker", "item": "demo/s"}),
            Path::Dispatch => json!({"item": "demo/b"}),
        };
        v.as_object().unwrap().clone()
    }

    async fn write<T, F>(&self, origin: Origin, f: F) -> T
    where
        F: FnOnce(&mut herd_store::Tx<'_>) -> herd_store::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.f.store.write(origin, f).await.unwrap()
    }

    /// Files the command of `path` as herdd's submit does: the act check, `decide()`, and
    /// the row with the level and trace of that decision. Nothing runs it yet: the tests
    /// change the world first.
    async fn file(&mut self, path: Path) -> Command {
        self.n += 1;
        let id = format!("c_intenttest{:010}", self.n);
        let (caller, origin) = self.caller(path);
        let params = self.params(path);
        let ac = self
            .f
            .exec
            .check(path.kind(), &params, &caller, None)
            .await
            .unwrap_or_else(|r| panic!("{path:?} does not pass its check: {r:?}"));
        let d = ac.decision;
        let (decided, reason) = match d.as_ {
            DecidedAs::Approved => (Decided::Approved, None),
            DecidedAs::Suggested => (Decided::Suggested, d.reason.clone()),
            other => panic!("{path:?} was decided {other:?}"),
        };
        let mut new = NewCommand::new(id.clone(), path.kind(), decided)
            .params(Value::Object(params))
            .subject(Subject {
                plan: ac.facts.plan.clone(),
                item: ac.facts.item.clone(),
                session: ac.facts.session.clone(),
            })
            .expires_at(now() + 600_000);
        new.level = d.level;
        new.trace = Some(d.trace);
        new.reason = reason;
        new.rendered = ac.facts.rendered.clone();
        self.write(origin, move |tx| tx.submit_command(new).map(drop))
            .await;
        self.f.command(&id).await
    }

    /// The owner clicks Approve on the board, as herdd's `cmd.approve` does: the full
    /// `decide()` again for the command as it was sent, and the row then holds that
    /// decision. Below `click` a card has no Approve.
    async fn owner_approves(&self, id: &str) -> Command {
        let ac = self.f.exec.check_stored(id).await.expect("the check");
        let level = ac.decision.level.expect("a kind with a level");
        assert!(level >= Level::Click, "no Approve at {level}");
        let again = Redecision::new(level, ac.decision.trace);
        let cid = id.to_string();
        self.write(Origin::owner(), move |tx| tx.approve_command(&cid, again))
            .await
    }

    /// The kind is `auto` now for the command of `path`, by what `cause` will take away.
    async fn raise(&self, path: Path, cause: Cause) {
        let kind = path.kind();
        match cause {
            Cause::AwayEnded => {
                self.write(Origin::owner(), move |tx| {
                    tx.create_grant(NewGrant {
                        id: "g_away_0001".into(),
                        origin: GrantOrigin::Away,
                        plan_id: None,
                        repo: None,
                        kinds: vec![kind],
                        level: Level::Auto,
                        expires_at: now() + 3_600_000,
                    })
                    .map(drop)
                })
                .await;
            }
            Cause::SwitchRevoked | Cause::HoldAdded => {
                self.write(Origin::owner(), move |tx| {
                    let switch = NewGrant {
                        id: "g_lane_0001".into(),
                        origin: GrantOrigin::Lane,
                        plan_id: None,
                        repo: None,
                        kinds: vec![kind],
                        level: Level::Auto,
                        expires_at: now() + 3_600_000,
                    };
                    tx.create_lane_grant(switch, "docs", Light::Dark).map(drop)
                })
                .await;
            }
            Cause::Lowered(_)
            | Cause::Paused
            | Cause::NoWorkerLimit
            | Cause::NotLed
            | Cause::Untrusted => self.set_level(kind, Level::Auto),
        }
    }

    fn set_level(&self, kind: CommandKind, level: Level) {
        self.f.set_profile(|p| {
            p.policy.as_mut().unwrap().levels.insert(kind, level);
        });
    }

    /// What happens between the filing and the act.
    async fn happen(&self, path: Path, cause: Cause) {
        let item = path.item();
        match cause {
            Cause::AwayEnded => {
                self.write(Origin::owner(), |tx| {
                    tx.revoke_grant("g_away_0001").map(drop)
                })
                .await
            }
            Cause::SwitchRevoked => {
                self.write(Origin::owner(), |tx| {
                    tx.revoke_grant("g_lane_0001").map(drop)
                })
                .await
            }
            Cause::HoldAdded => {
                self.write(Origin::owner(), move |tx| {
                    tx.hold_lit(
                        item,
                        HoldSource::Force,
                        &Origin::owner().actor,
                        "a look first",
                    )
                    .map(drop)
                })
                .await
            }
            Cause::Lowered(to) => self.set_level(path.kind(), to),
            Cause::Paused => {
                self.write(Origin::owner(), |tx| tx.set_pause(true, None).map(drop))
                    .await
            }
            Cause::NoWorkerLimit => self.f.set_profile(|p| {
                p.policy.as_mut().unwrap().dispatch = Some(DispatchCfg {
                    max_workers: 0,
                    max_workers_per_plan: 0,
                });
            }),
            Cause::NotLed => {
                // The item changes after the merge that led to it.
                self.write(Origin::herdd(), move |tx| {
                    tx.set_item(
                        item,
                        ItemPatch {
                            title: Some("Changed since".into()),
                            ..ItemPatch::default()
                        },
                    )
                    .map(drop)
                })
                .await
            }
            Cause::Untrusted => self.f.set_profile(|p| {
                p.policy_hash = Some("0".repeat(64));
                p.policy_trusted = false;
            }),
        }
    }

    /// How many requests since `mark` did more than list or describe: anything typed,
    /// started, closed or read from a screen.
    fn acted(&self, mark: usize) -> Vec<String> {
        self.f.fake.requests()[mark..]
            .iter()
            .filter(|r| !LISTING.contains(&r.method.as_str()))
            .map(|r| r.method.clone())
            .collect()
    }

    /// Hands the command to the executor and waits until it is no longer `approved`: it
    /// went back, was refused, or its intent was recorded and it runs. A start is not waited
    /// out: whether the fake agent ever comes up is not what these tests ask.
    async fn act(&self, id: &str) -> Command {
        self.f.exec.run(id);
        for _ in 0..400 {
            let c = self.f.command(id).await;
            if c.status != CommandStatus::Approved {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{id} is still approved");
    }
}

fn ran(c: &Command) -> bool {
    c.started_at.is_some()
}

fn last_layer(c: &Command) -> Value {
    c.trace
        .as_ref()
        .map(|t| t.to_value())
        .and_then(|t| t.as_array().and_then(|a| a.last().cloned()))
        .unwrap_or(Value::Null)
}

/// What the reason says after the two levels, for a cause.
fn because(path: Path, cause: Cause) -> String {
    match cause {
        Cause::AwayEnded => "the away window that raised it has ended".into(),
        Cause::SwitchRevoked => "the switch of lane docs has ended".into(),
        Cause::HoldAdded => "its item was forced Lit".into(),
        Cause::Lowered(to) => format!("policy.toml gives {} level {to} now", path.kind()),
        Cause::NoWorkerLimit => "[dispatch] sets no max_workers".into(),
        Cause::NotLed => "dispatch.next runs at auto only when herd saw the pull request".into(),
        Cause::Untrusted => "herd could not match the approved policy.toml".into(),
        Cause::Paused => unreachable!(),
    }
}

/// The causes that leave the kind at `click`, for a path.
fn causes(path: Path) -> Vec<Cause> {
    let mut out = vec![
        Cause::AwayEnded,
        Cause::SwitchRevoked,
        Cause::HoldAdded,
        Cause::Lowered(Level::Click),
        Cause::Untrusted,
    ];
    if path == Path::Dispatch {
        out.extend([Cause::NoWorkerLimit, Cause::NotLed]);
    }
    out
}

/// herd approved the command by itself at `auto`, and before it acts the level falls to
/// `click`: on every path the command goes back to wait for the owner's click and nothing
/// reaches herdr. Run again it still does nothing, and once the owner approves it, it runs.
///
/// The mistake this catches: a command nobody clicked that ran at `click` because it was
/// already queued when the window ended, the switch was revoked, or the item was held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_herd_approved_by_itself_waits_for_a_click_once_its_level_fell() {
    for path in PATHS {
        for cause in causes(path) {
            let what = format!("{path:?}, {cause:?}");
            let mut w = world().await;
            w.raise(path, cause).await;
            let c = w.file(path).await;
            assert_eq!(c.status, CommandStatus::Approved, "{what}: {c:?}");
            assert_eq!(c.level.as_deref(), Some("auto"), "{what}");
            // Nobody clicked: the row says herd approved it.
            assert_eq!(c.approved_by.as_deref(), Some("herd"), "{what}");

            w.happen(path, cause).await;
            let mark = w.f.mark();
            let c = w.act(&c.id).await;
            assert_eq!(c.status, CommandStatus::Suggested, "{what}: {c:?}");
            assert_eq!(c.level.as_deref(), Some("click"), "{what}");
            assert!(!ran(&c), "{what}");
            assert_eq!(w.acted(mark), Vec::<String>::new(), "{what}");
            // The card says why it waits, and nobody is on record as its approver now.
            let reason = c.reason.clone().unwrap_or_default();
            let head = format!("{LEVEL_FELL} from auto to click before herd acted: ");
            assert!(reason.starts_with(&head), "{what}: {reason}");
            assert!(reason.contains(&because(path, cause)), "{what}: {reason}");
            assert_eq!(c.approved_by, None, "{what}");
            // The stored trace is the decision that sent it back.
            assert_eq!(
                last_layer(&c),
                json!({"layer": "sent_back", "level": "click", "from": "auto",
                       "approved_by": "herd", "why": reason}),
                "{what}"
            );

            // It does not loop: the executor finds nothing to run, however often it looks.
            w.f.exec.run(&c.id);
            w.f.exec.rescan();
            tokio::time::sleep(Duration::from_millis(60)).await;
            let again = w.f.command(&c.id).await;
            assert_eq!(again.status, CommandStatus::Suggested, "{what}");
            assert_eq!(w.acted(mark), Vec::<String>::new(), "{what}");

            // The owner's click runs it, at the level it has now.
            let c = w.owner_approves(&c.id).await;
            assert_eq!(c.status, CommandStatus::Approved, "{what}");
            assert_eq!(c.approved_by.as_deref(), Some("owner"), "{what}");
            let c = w.act(&c.id).await;
            assert!(ran(&c), "{what}: {c:?}");
            assert_eq!(c.level.as_deref(), Some("click"), "{what}");
        }
    }
}

/// The owner clicked Approve on the card while its level was `auto`, so the row holds
/// `auto` as herd's own would. It is told apart by the stored approver, not by the level:
/// when the level falls to `click`, the owner's command still runs.
///
/// The mistake this catches: reading "stored at `auto`" as "herd approved it".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_owner_clicked_still_runs_at_click_on_every_path() {
    for path in PATHS {
        for cause in causes(path) {
            let what = format!("{path:?}, {cause:?}");
            let mut w = world().await;
            w.raise(path, cause).await;
            // Filed during a pause, it waits as a card at `auto`; the owner resumes and
            // clicks Approve.
            w.write(Origin::owner(), |tx| tx.set_pause(true, None).map(drop))
                .await;
            let c = w.file(path).await;
            assert_eq!(c.status, CommandStatus::Suggested, "{what}: {c:?}");
            assert_eq!(c.reason.as_deref(), Some("paused"), "{what}");
            w.write(Origin::owner(), |tx| tx.set_pause(false, None).map(drop))
                .await;
            let c = w.owner_approves(&c.id).await;
            assert_eq!(c.status, CommandStatus::Approved, "{what}");
            assert_eq!(c.level.as_deref(), Some("auto"), "{what}");
            assert_eq!(c.approved_by.as_deref(), Some("owner"), "{what}");

            w.happen(path, cause).await;
            let c = w.act(&c.id).await;
            assert!(ran(&c), "{what}: {c:?}");
            assert_ne!(c.status, CommandStatus::Suggested, "{what}");
        }
    }
}

/// The typing act end to end: sent back, nothing is typed; approved by the owner, the text
/// goes in once, and a second look types nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_nudge_sent_back_types_nothing_and_types_once_when_the_owner_approves() {
    let mut w = world().await;
    w.raise(Path::Act, Cause::AwayEnded).await;
    let c = w.file(Path::Act).await;
    w.happen(Path::Act, Cause::AwayEnded).await;
    let c = w.f.run(&c.id).await;
    assert_eq!(c.status, CommandStatus::Suggested, "{c:?}");
    assert_eq!(w.f.prompts(), 0);
    w.owner_approves(&c.id).await;
    let c = w.f.run(&c.id).await;
    assert_eq!(c.status, CommandStatus::Done, "{c:?}");
    assert_eq!(w.f.prompts(), 1);
    let c = w.f.run(&c.id).await;
    assert_eq!(c.status, CommandStatus::Done);
    assert_eq!(w.f.prompts(), 1);
}

/// Below `click` there is no card to approve, as before: at `suggest` the command goes back
/// as a suggestion whoever approved it, at `observe` and `off` it ends refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn below_click_nothing_runs_whoever_approved_it() {
    for path in PATHS {
        for owner in [false, true] {
            for (to, want) in [
                (Level::Suggest, (CommandStatus::Suggested, None)),
                (
                    Level::Observe,
                    (CommandStatus::Refused, Some("level_observe")),
                ),
                (Level::Off, (CommandStatus::Refused, Some("level_off"))),
            ] {
                let what = format!("{path:?}, owner {owner}, now {to}");
                let cause = Cause::Lowered(to);
                let mut w = world().await;
                w.raise(path, cause).await;
                let c = if owner {
                    // A card at `click` that the owner approved.
                    w.set_level(path.kind(), Level::Click);
                    let c = w.file(path).await;
                    w.owner_approves(&c.id).await
                } else {
                    w.file(path).await
                };
                assert_eq!(c.status, CommandStatus::Approved, "{what}: {c:?}");
                w.happen(path, cause).await;
                let mark = w.f.mark();
                let c = w.act(&c.id).await;
                assert_eq!(c.status, want.0, "{what}: {c:?}");
                assert!(!ran(&c), "{what}");
                assert_eq!(w.acted(mark), Vec::<String>::new(), "{what}");
                match want.1 {
                    Some(reason) => assert_eq!(c.reason.as_deref(), Some(reason), "{what}"),
                    None => {
                        let from = if owner { "click" } else { "auto" };
                        assert_eq!(
                            c.reason.as_deref(),
                            Some(
                                format!(
                                    "{LEVEL_FELL} from {from} to suggest before herd acted: \
                                     policy.toml gives {} level suggest now",
                                    path.kind()
                                )
                                .as_str()
                            ),
                            "{what}"
                        );
                        assert_eq!(c.level.as_deref(), Some("suggest"), "{what}");
                        assert_eq!(c.approved_by, None, "{what}");
                    }
                }
            }
        }
    }
}

/// Pause holds every act and changes nothing else, as before: the command goes back with
/// reason `paused`, keeps the level it was stored with, and resuming approves nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_holds_every_path_and_resuming_approves_nothing() {
    for path in PATHS {
        let what = format!("{path:?}");
        let mut w = world().await;
        w.raise(path, Cause::Paused).await;
        let c = w.file(path).await;
        assert_eq!(c.status, CommandStatus::Approved, "{what}: {c:?}");
        // The pause itself takes every approved command back.
        w.happen(path, Cause::Paused).await;
        let mark = w.f.mark();
        let c = w.f.command(&c.id).await;
        assert_eq!(c.status, CommandStatus::Suggested, "{what}: {c:?}");
        assert_eq!(c.reason.as_deref(), Some("paused"), "{what}");
        assert_eq!(c.level.as_deref(), Some("auto"), "{what}");
        assert_eq!(c.approved_by, None, "{what}");
        w.write(Origin::owner(), |tx| tx.set_pause(false, None).map(drop))
            .await;
        w.f.exec.run(&c.id);
        w.f.exec.rescan();
        tokio::time::sleep(Duration::from_millis(60)).await;
        let c = w.f.command(&c.id).await;
        assert_eq!(c.status, CommandStatus::Suggested, "{what}");
        assert_eq!(w.acted(mark), Vec::<String>::new(), "{what}");
    }
}

/// While the level stays `auto`, what herd approved runs: the rule takes nothing away from
/// a window that is still open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_herd_approved_runs_while_its_level_is_still_auto() {
    for path in PATHS {
        for cause in [
            Cause::AwayEnded,
            Cause::SwitchRevoked,
            Cause::Lowered(Level::Click),
        ] {
            let what = format!("{path:?}, {cause:?}");
            let mut w = world().await;
            w.raise(path, cause).await;
            let c = w.file(path).await;
            assert_eq!(c.approved_by.as_deref(), Some("herd"), "{what}");
            let c = w.act(&c.id).await;
            assert!(ran(&c), "{what}: {c:?}");
            assert_eq!(c.level.as_deref(), Some("auto"), "{what}");
        }
    }
}
