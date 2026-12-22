//! The decision right before herd acts (profile.md section 3, "The three decisions"), as one
//! table: who approved the stored command and at which level, the level `decide()` gives it
//! now, and what made the level fall. `at_intent` is the one rule every kind and every path
//! shares; the executor's tests run it on each path.

use herd_profile::files::{parse_policy, DispatchCfg, LaneItem, PolicyToml};
use herd_profile::policy::{
    at_intent, decide, AtIntent, Caller, DecideInput, DecidedAs, Decision, GrantView, Stored,
    Subject, SwitchView, LEVEL_FELL, NO_APPROVER,
};
use herd_protocol::{ActorKind, ApprovedBy, Channel, CommandKind, DoneRule, Level, Light, Role};
use serde_json::{json, Value};

use CommandKind as K;

fn herdd() -> Caller {
    Caller {
        actor: ActorKind::Herdd,
        channel: Channel::Internal,
        role: None,
    }
}

fn planner() -> Caller {
    Caller {
        actor: ActorKind::Session,
        channel: Channel::Socket,
        role: Some(Role::Planner),
    }
}

fn owner_web() -> Caller {
    Caller {
        actor: ActorKind::Owner,
        channel: Channel::Web,
        role: None,
    }
}

/// A policy that sets `kind` to `level`, with a `[dispatch]` table that lets herd start
/// items by itself and one lane, `docs`, whose dark light runs every kind of this table.
fn policy(kind: CommandKind, level: Level) -> PolicyToml {
    let mut p = parse_policy(
        r#"schema = 0

[dispatch]
max_workers = 4

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto", "session.wake" = "auto", "dispatch.next" = "auto", "session.close" = "auto", "pr_session.start" = "auto", "session.restart" = "auto" }
max_hours = 8
"#,
    )
    .expect("the policy parses");
    p.levels.insert(kind, level);
    p
}

fn away(kinds: &[CommandKind]) -> GrantView {
    GrantView {
        kinds: kinds.to_vec(),
        level: Level::Auto,
        plan: None,
        repo: None,
    }
}

fn dark() -> SwitchView {
    SwitchView {
        id: "g_docs_dark".into(),
        lane: "docs".into(),
        light: Light::Dark,
        kinds: vec![
            K::NudgeContinue,
            K::SessionWake,
            K::DispatchNext,
            K::SessionClose,
            K::PrSessionStart,
            K::SessionRestart,
        ],
        level: Level::Auto,
    }
}

fn hold() -> herd_protocol::types::Hold {
    herd_protocol::types::Hold {
        id: "force:owner".into(),
        source: "force".into(),
        reason: "a look first".into(),
        by: herd_protocol::types::WireActor {
            kind: "owner".into(),
            id: String::new(),
        },
        at: "2026-12-19T10:00:00.000Z".into(),
    }
}

fn docs_item(holds: &[herd_protocol::types::Hold]) -> LaneItem<'_> {
    LaneItem {
        plan: "demo",
        repo: Some("example-org/docs"),
        done_rule: DoneRule::PrMerged,
        holds,
        holds_unread: false,
        pr: None,
    }
}

/// Everything about one decision that a test changes between the decision that let a
/// command run and the one right before herd acts.
#[derive(Clone)]
struct World {
    kind: CommandKind,
    caller: Caller,
    policy: PolicyToml,
    grants: Vec<GrantView>,
    switches: Vec<SwitchView>,
    holds: Vec<herd_protocol::types::Hold>,
    in_lane: bool,
    bare: bool,
    paused: bool,
}

impl World {
    fn new(kind: CommandKind, level: Level) -> World {
        World {
            kind,
            caller: herdd(),
            policy: policy(kind, level),
            grants: Vec::new(),
            switches: Vec::new(),
            holds: Vec::new(),
            in_lane: false,
            bare: false,
            paused: false,
        }
    }

    fn decide(&self) -> Decision {
        decide(&DecideInput {
            kind: self.kind,
            caller: self.caller,
            subject: Subject {
                plan: Some("demo"),
                repo: self.in_lane.then_some("example-org/docs"),
                repo_public: Some(false),
                item: self.in_lane.then(|| docs_item(&self.holds)),
                switches: &self.switches,
                bare: self.bare,
                ..Subject::default()
            },
            policy: Some(&self.policy),
            public_auto: false,
            grants: &self.grants,
            paused: self.paused,
            cap_used: None,
        })
    }

    fn level(mut self, level: Level) -> World {
        self.policy.levels.insert(self.kind, level);
        self
    }
}

/// What the row of a command says after the decision `d` let it run for `by`.
fn stored(by: Option<ApprovedBy>, d: &Decision) -> Stored<'_> {
    Stored {
        approved_by: by,
        level: d.level,
        trace: Some(&d.trace),
    }
}

/// The outcome in a word, for the tables below.
fn word(a: &AtIntent) -> String {
    match a {
        AtIntent::Go => "go".into(),
        AtIntent::Back { level, .. } => match level {
            Some(l) => format!("back:{l}"),
            None => "back:kept".into(),
        },
        AtIntent::Refuse(r) => format!("refuse:{r}"),
    }
}

fn back_reason(a: &AtIntent) -> &str {
    match a {
        AtIntent::Back { reason, .. } => reason,
        other => panic!("not sent back: {other:?}"),
    }
}

fn last_layer(a: &AtIntent) -> Value {
    match a {
        AtIntent::Back { trace: Some(t), .. } => t.as_array().unwrap().last().cloned().unwrap(),
        other => panic!("no trace: {other:?}"),
    }
}

/// The kinds with a level that act, one or more for each path that acts: the typing acts,
/// `session.close`, `session.restart`, and the three starts.
const KINDS: &[CommandKind] = &[
    K::NudgeContinue,
    K::NudgeReport,
    K::NudgeCi,
    K::NudgeConflict,
    K::SessionWake,
    K::SessionClose,
    K::SessionRestart,
    K::SessionStart,
    K::DispatchNext,
    K::PrSessionStart,
];

/// The caller whose command of `kind` herd runs by itself at `auto`: a planner for
/// `session.start` (every other caller stops at `click`), herdd for the rest.
fn auto_caller(kind: CommandKind) -> Caller {
    if kind == K::SessionStart {
        planner()
    } else {
        herdd()
    }
}

/// The rule itself: who approved the stored command, against the level it has now. The
/// mistake this catches is the one the rule was written for: a command nobody clicked that
/// still ran when its level had fallen to `click`.
#[test]
fn the_stored_approver_against_the_level_now_for_every_kind() {
    use Level::*;
    // (who approved it, the level it was approved at, the level now) -> what happens.
    let table: &[(Option<ApprovedBy>, Level, Level, &str)] = &[
        // herd approved it by itself at `auto`: it runs only while it is still `auto`.
        (Some(ApprovedBy::Herd), Auto, Auto, "go"),
        (Some(ApprovedBy::Herd), Auto, Click, "back:click"),
        (Some(ApprovedBy::Herd), Auto, Suggest, "back:suggest"),
        (
            Some(ApprovedBy::Herd),
            Auto,
            Observe,
            "refuse:level_observe",
        ),
        (Some(ApprovedBy::Herd), Auto, Off, "refuse:level_off"),
        // The owner clicked Approve while it was at `click`: it keeps running at `click`.
        (Some(ApprovedBy::Owner), Click, Auto, "go"),
        (Some(ApprovedBy::Owner), Click, Click, "go"),
        (Some(ApprovedBy::Owner), Click, Suggest, "back:suggest"),
        (
            Some(ApprovedBy::Owner),
            Click,
            Observe,
            "refuse:level_observe",
        ),
        (Some(ApprovedBy::Owner), Click, Off, "refuse:level_off"),
        // The owner clicked Approve on a card while its level was `auto`: the stored level
        // is `auto`, and it is still the owner's click.
        (Some(ApprovedBy::Owner), Auto, Click, "go"),
        (Some(ApprovedBy::Owner), Auto, Suggest, "back:suggest"),
        // A row that names no approver (approved before the column existed) is nobody's
        // click: it counts as herd's own.
        (None, Auto, Auto, "go"),
        (None, Auto, Click, "back:click"),
        (None, Click, Click, "back:click"),
        (None, Click, Suggest, "back:suggest"),
        (None, Click, Off, "refuse:level_off"),
    ];
    for &kind in KINDS {
        for &(by, was, now, want) in table {
            let mut then = World::new(kind, was);
            then.caller = auto_caller(kind);
            let before = then.decide();
            assert_eq!(before.level, Some(was), "{kind} then");
            let after = then.clone().level(now).decide();
            let got = at_intent(kind, &stored(by, &before), &after);
            assert_eq!(word(&got), want, "{kind}: {by:?} at {was}, now {now}");
        }
    }
}

/// The owner's own request on the board is the click itself (step 6): it is stored at
/// whatever level the kind has, `suggest` included, and runs at every level but `off`.
#[test]
fn the_owners_own_request_on_the_board_runs_at_every_level_but_off() {
    use Level::*;
    for &kind in KINDS {
        for was in [Suggest, Click, Auto] {
            for (now, want) in [
                (Auto, "go"),
                (Click, "go"),
                (Suggest, "go"),
                (Observe, "go"),
                (Off, "refuse:level_off"),
            ] {
                let mut then = World::new(kind, was);
                then.caller = owner_web();
                let before = then.decide();
                assert_eq!(before.as_, DecidedAs::Approved, "{kind} at {was}");
                let after = then.clone().level(now).decide();
                let got = at_intent(kind, &stored(Some(ApprovedBy::Owner), &before), &after);
                assert_eq!(word(&got), want, "{kind}: stored at {was}, now {now}");
            }
        }
    }
}

/// A kind without a level has no level to fall: its command runs, whoever let it.
#[test]
fn a_kind_without_a_level_is_not_sent_back() {
    for kind in [K::RuleExec, K::PaneFocus, K::PaneReply] {
        let w = World::new(K::NudgeContinue, Level::Suggest);
        let d = World { kind, ..w }.decide();
        assert_eq!(d.level, None, "{kind}");
        for by in [Some(ApprovedBy::Herd), Some(ApprovedBy::Owner), None] {
            assert_eq!(at_intent(kind, &stored(by, &d), &d), AtIntent::Go, "{kind}");
        }
    }
}

/// One cause of a fallen level: the world when herd approved the command by itself, and the
/// same world right before herd acts.
struct Cause {
    name: &'static str,
    kind: CommandKind,
    then: World,
    now: World,
    /// The level right before herd acts.
    level: Level,
    /// What the reason says after the two levels.
    because: &'static str,
}

fn causes() -> Vec<Cause> {
    let mut out = Vec::new();
    // Every kind an away window, a lane's switch or the file can raise to `auto` for herdd.
    for &kind in KINDS.iter().filter(|k| **k != K::SessionStart) {
        let base = World::new(kind, Level::Click);
        // An away window raised it, and the window ended (its time passed, or the owner
        // ended it): no grant is live.
        let mut then = base.clone();
        then.grants = vec![away(&[kind])];
        out.push(Cause {
            name: "the away window ended",
            kind,
            then,
            now: base.clone(),
            level: Level::Click,
            because: "the away window that raised it has ended",
        });
        // A lane's switch raised it, and the switch ended or was revoked.
        let mut lane = base.clone();
        lane.in_lane = true;
        if !matches!(kind, K::NudgeReport | K::NudgeCi | K::NudgeConflict) {
            let mut then = lane.clone();
            then.switches = vec![dark()];
            out.push(Cause {
                name: "the lane's switch was revoked",
                kind,
                then: then.clone(),
                now: lane.clone(),
                level: Level::Click,
                because: "the switch of lane docs has ended",
            });
            // The switch is still on, and the item was forced Lit: a hold.
            let mut held = then.clone();
            held.holds = vec![hold()];
            out.push(Cause {
                name: "a hold was put on the item",
                kind,
                then,
                now: held,
                level: Level::Click,
                because: "its item was forced Lit",
            });
        }
        // The file said `auto`, and says less now.
        for (to, because) in [(Level::Click, "click"), (Level::Suggest, "suggest")] {
            out.push(Cause {
                name: "the level was lowered in policy.toml",
                kind,
                then: base.clone().level(Level::Auto),
                now: base.clone().level(to),
                level: to,
                because: match because {
                    "click" => "policy.toml gives it level click now",
                    _ => "policy.toml gives it level suggest now",
                },
            });
        }
    }
    // The two ceilings of `dispatch.next`.
    let auto = World::new(K::DispatchNext, Level::Auto);
    let mut no_limit = auto.clone();
    no_limit.policy.dispatch = Some(DispatchCfg {
        max_workers: 0,
        max_workers_per_plan: 0,
    });
    out.push(Cause {
        name: "max_workers was taken out",
        kind: K::DispatchNext,
        then: auto.clone(),
        now: no_limit,
        level: Level::Click,
        because: "[dispatch] sets no max_workers",
    });
    let mut bare = auto.clone();
    bare.bare = true;
    out.push(Cause {
        name: "no watched merge leads to the item any more",
        kind: K::DispatchNext,
        then: auto,
        now: bare,
        level: Level::Click,
        because: "dispatch.next runs at auto only when herd saw the pull request",
    });
    // A planner's `session.start` runs at `auto` from the file.
    let mut start = World::new(K::SessionStart, Level::Auto);
    start.caller = planner();
    out.push(Cause {
        name: "the level was lowered in policy.toml",
        kind: K::SessionStart,
        then: start.clone(),
        now: start.level(Level::Click),
        level: Level::Click,
        because: "policy.toml gives it level click now",
    });
    out
}

/// Each cause, for each kind it can reach: what herd approved by itself goes back to wait
/// at the level it has now, and the reason and the stored trace say what happened. The same
/// command with the owner's click behind it runs.
#[test]
fn every_cause_sends_back_what_herd_approved_and_leaves_what_the_owner_clicked() {
    let all = causes();
    assert!(all.len() > 40, "the table shrank: {}", all.len());
    for c in &all {
        let what = format!("{} ({})", c.name, c.kind);
        let before = c.then.decide();
        assert_eq!(before.as_, DecidedAs::Approved, "{what}: {before:?}");
        assert_eq!(before.level, Some(Level::Auto), "{what}");
        let after = c.now.decide();
        assert_eq!(after.level, Some(c.level), "{what}: {after:?}");

        // herd approved it by itself: it does not run.
        let got = at_intent(c.kind, &stored(Some(ApprovedBy::Herd), &before), &after);
        assert_eq!(word(&got), format!("back:{}", c.level), "{what}");
        let reason = back_reason(&got);
        let head = format!("{LEVEL_FELL} from auto to {} before herd acted: ", c.level);
        assert!(reason.starts_with(&head), "{what}: {reason}");
        let because = c.because.replace(" it ", &format!(" {} ", c.kind));
        assert!(
            reason[head.len()..].contains(&because) || reason[head.len()..].contains(c.because),
            "{what}: {reason}"
        );
        // The trace to store is the decision that sent it back, and its last layer says so.
        assert_eq!(
            last_layer(&got),
            json!({"layer": "sent_back", "level": c.level.as_str(), "from": "auto",
                   "approved_by": "herd", "why": reason}),
            "{what}"
        );
        let AtIntent::Back { trace: Some(t), .. } = &got else {
            unreachable!()
        };
        let layers = t.as_array().unwrap();
        assert_eq!(
            &layers[..layers.len() - 1],
            after.trace.as_array().unwrap().as_slice(),
            "{what}"
        );

        // The owner approved it on the board: at `click` it is still the owner's decision.
        let got = at_intent(c.kind, &stored(Some(ApprovedBy::Owner), &before), &after);
        let want = if c.level >= Level::Click {
            "go".to_string()
        } else {
            format!("back:{}", c.level)
        };
        assert_eq!(word(&got), want, "{what}, approved by the owner");
    }
}

/// Pause holds every act, the owner's own too, and changes nothing else: the command goes
/// back with reason `paused` and keeps the level and trace it was stored with.
#[test]
fn pause_sends_back_with_its_own_reason_and_keeps_the_stored_level() {
    for &kind in KINDS {
        let mut then = World::new(kind, Level::Auto);
        then.caller = auto_caller(kind);
        let before = then.decide();
        let mut paused = then.clone();
        paused.paused = true;
        let after = paused.decide();
        for by in [ApprovedBy::Herd, ApprovedBy::Owner] {
            assert_eq!(
                at_intent(kind, &stored(Some(by), &before), &after),
                AtIntent::Back {
                    reason: "paused".into(),
                    level: None,
                    trace: None
                },
                "{kind} {by}"
            );
        }
    }
}

/// Two causes at once are both named, and a level that fell for no cause the traces show
/// still says from where to where.
#[test]
fn the_reason_names_every_cause_the_traces_show_and_guesses_none() {
    // An away window and a lane's switch both raised it; both are gone.
    let base = World::new(K::NudgeContinue, Level::Suggest);
    let mut then = base.clone();
    then.in_lane = true;
    then.grants = vec![away(&[K::NudgeContinue])];
    then.switches = vec![dark()];
    let mut now = base.clone();
    now.in_lane = true;
    let (before, after) = (then.decide(), now.decide());
    let got = at_intent(
        K::NudgeContinue,
        &stored(Some(ApprovedBy::Herd), &before),
        &after,
    );
    assert_eq!(
        back_reason(&got),
        "its level fell from auto to suggest before herd acted: the away window that raised \
         it has ended; the switch of lane docs has ended"
    );
    // Only the away window ended: the switch still gives `auto`, so it runs.
    let mut still = now.clone();
    still.switches = vec![dark()];
    assert_eq!(
        at_intent(
            K::NudgeContinue,
            &stored(Some(ApprovedBy::Herd), &before),
            &still.decide()
        ),
        AtIntent::Go
    );
    // No stored trace to compare with: the reason names the two levels and stops there.
    let bare = Stored {
        approved_by: Some(ApprovedBy::Herd),
        level: Some(Level::Auto),
        trace: None,
    };
    assert_eq!(
        back_reason(&at_intent(K::NudgeContinue, &bare, &base.decide())),
        "its level fell from auto to suggest before herd acted"
    );
    // No approver and no fall: the reason says that herd cannot tell.
    let nobody = Stored {
        approved_by: None,
        level: Some(Level::Click),
        trace: None,
    };
    let click = base.clone().level(Level::Click).decide();
    assert_eq!(
        back_reason(&at_intent(K::NudgeContinue, &nobody, &click)),
        NO_APPROVER
    );
}

/// A lane's table that gives less now, and an item that left its lane, each say so.
#[test]
fn a_lower_table_and_a_moved_item_are_named() {
    let base = World::new(K::NudgeContinue, Level::Suggest);
    let mut then = base.clone();
    then.in_lane = true;
    then.switches = vec![dark()];
    let before = then.decide();
    // The dark table gives `click` now: the live switch follows the approved file.
    let mut lower = then.clone();
    lower.policy.lane[0]
        .dark
        .insert(K::NudgeContinue, Level::Click);
    let got = at_intent(
        K::NudgeContinue,
        &stored(Some(ApprovedBy::Herd), &before),
        &lower.decide(),
    );
    assert_eq!(
        back_reason(&got),
        "its level fell from auto to click before herd acted: the switch of lane docs raises \
         it only to click now"
    );
    // The item is in no lane any more (its repository changed).
    let mut moved = then.clone();
    moved.in_lane = false;
    let got = at_intent(
        K::NudgeContinue,
        &stored(Some(ApprovedBy::Herd), &before),
        &moved.decide(),
    );
    assert_eq!(
        back_reason(&got),
        "its level fell from auto to suggest before herd acted: its item is not in lane docs \
         any more"
    );
}

/// The board shows the reason of a command that was sent back, and for a `dispatch.next`
/// puts it after herd's line about the item. It knows such a reason by how it begins
/// (`SENT_BACK` in the board's `attention.ts`), so the two must begin the same way.
#[test]
fn the_board_knows_the_reasons_of_a_command_that_was_sent_back() {
    let board = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../herdd/web/v2/src/attention.ts"
    ))
    .expect("the board's attention.ts");
    let line = board
        .lines()
        .find(|l| l.starts_with("export const SENT_BACK"))
        .expect("SENT_BACK in attention.ts");
    assert!(line.contains(&format!("{LEVEL_FELL} ")), "{line}");
    let head = NO_APPROVER.split(',').next().unwrap();
    assert!(line.contains(head), "{line}");
}
