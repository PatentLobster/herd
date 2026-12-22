//! `[backpressure]` in `policy.toml` (profile.md section 3, "`[backpressure]`"): the table, the
//! ceiling of step 4 that drops a start of new work in a dim or dark lane to `suggest` while
//! enough waits for the owner, what applies at once and what waits, and the card's sentences.

use herd_profile::ack::{classify, ChangeClass};
use herd_profile::diff::policy_changes;
use herd_profile::files::{parse_policy, BackpressureCfg, LaneItem, PolicyToml};
use herd_profile::policy::{
    at_intent, decide, Caller, DecideInput, DecidedAs, Decision, Stored, Subject, SwitchView,
    WAITING_UNREAD,
};
use herd_protocol::{ActorKind, ApprovedBy, Channel, CommandKind, DoneRule, Level, Light, Role};
use serde_json::{json, Value};

use CommandKind as K;

const BASE: &str = "schema = 0\n";

/// Starts at `auto`, three lanes by repository and backpressure at 2.
const POLICY: &str = r#"schema = 0

[levels]
"session.start" = "auto"
"dispatch.next" = "auto"
"nudge.continue" = "suggest"

[dispatch]
max_workers = 4

[backpressure]
waiting = 2

[[lane]]
name = "quiet"
match = { repo = "example-org/quiet" }
dim = { "nudge.continue" = "click" }
max_hours = 8

[[lane]]
name = "night"
match = { repo = "example-org/night" }
dark = { "nudge.continue" = "auto" }
max_hours = 8

[[lane]]
name = "day"
match = { repo = "example-org/day" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

fn policy() -> PolicyToml {
    parse_policy(POLICY).expect("the policy parses and is valid")
}

fn item(repo: &'static str) -> LaneItem<'static> {
    LaneItem {
        plan: "demo",
        repo: Some(repo),
        done_rule: DoneRule::Manual,
        holds: &[],
        holds_unread: false,
        pr: None,
    }
}

fn switch(lane: &str, light: Light) -> SwitchView {
    SwitchView {
        id: format!("g_{lane}"),
        lane: lane.to_string(),
        light,
        kinds: vec![K::NudgeContinue],
        level: Level::Auto,
    }
}

/// quiet is dim, night is dark, day is Lit.
fn switches() -> Vec<SwitchView> {
    vec![switch("quiet", Light::Dim), switch("night", Light::Dark)]
}

fn planner() -> Caller {
    Caller {
        actor: ActorKind::Session,
        channel: Channel::Socket,
        role: Some(Role::Planner),
    }
}

fn herdd() -> Caller {
    Caller {
        actor: ActorKind::Herdd,
        channel: Channel::Internal,
        role: None,
    }
}

fn owner_web() -> Caller {
    Caller {
        actor: ActorKind::Owner,
        channel: Channel::Web,
        role: None,
    }
}

fn start(
    p: &PolicyToml,
    kind: CommandKind,
    caller: Caller,
    repo: &'static str,
    waiting: Option<u32>,
) -> Decision {
    let switches = switches();
    decide(&DecideInput {
        kind,
        caller,
        subject: Subject {
            plan: Some("demo"),
            repo: Some(repo),
            item: Some(item(repo)),
            switches: &switches,
            waiting,
            ..Subject::default()
        },
        policy: Some(p),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    })
}

fn caps(d: &Decision) -> Vec<Value> {
    d.trace
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| l["layer"] == "cap")
        .cloned()
        .collect()
}

#[test]
fn the_table_takes_one_number_of_1_or_more() {
    assert_eq!(parse_policy(BASE).unwrap().backpressure, None);
    let p = parse_policy(&format!("{BASE}[backpressure]\nwaiting = 5\n")).unwrap();
    assert_eq!(p.backpressure, Some(BackpressureCfg { waiting: 5 }));
    assert!(parse_policy(&format!("{BASE}[backpressure]\nwaiting = 0\n")).is_err());
    assert!(parse_policy(&format!("{BASE}[backpressure]\n")).is_err());
    assert!(parse_policy(&format!("{BASE}[backpressure]\nwait = 5\n")).is_err());
    // It is on at the number, not only past it.
    let b = BackpressureCfg { waiting: 2 };
    assert!(!b.on(1));
    assert!(b.on(2));
    assert!(b.on(3));
}

#[test]
fn under_the_number_nothing_changes() {
    let p = policy();
    for kind in [K::SessionStart, K::DispatchNext] {
        let caller = if kind == K::SessionStart {
            planner()
        } else {
            herdd()
        };
        for repo in ["example-org/quiet", "example-org/night", "example-org/day"] {
            let d = start(&p, kind, caller, repo, Some(1));
            assert_eq!(d.level, Some(Level::Auto), "{kind} in {repo}: {}", d.trace);
            assert!(caps(&d).is_empty(), "{}", d.trace);
        }
    }
}

#[test]
fn at_the_number_a_start_in_a_dim_or_dark_lane_drops_to_suggest_and_a_lit_one_does_not() {
    let p = policy();
    for kind in [K::SessionStart, K::DispatchNext] {
        let caller = if kind == K::SessionStart {
            planner()
        } else {
            herdd()
        };
        for (repo, lane, light) in [
            ("example-org/quiet", "quiet", "dim"),
            ("example-org/night", "night", "dark"),
        ] {
            let d = start(&p, kind, caller, repo, Some(2));
            assert_eq!(d.level, Some(Level::Suggest), "{kind}: {}", d.trace);
            assert_eq!(d.as_, DecidedAs::Suggested);
            assert_eq!(
                caps(&d),
                [
                    json!({"layer": "cap", "level": "suggest", "waiting": 2, "backpressure": 2,
                        "why": format!("backpressure: 2 wait for you, at least the 2 \
                                        [backpressure] sets, so a start in lane {lane} \
                                        ({light}) waits for you until fewer do")})
                ]
            );
        }
        let d = start(&p, kind, caller, "example-org/day", Some(5));
        assert_eq!(d.level, Some(Level::Auto), "a Lit lane: {}", d.trace);
        // An item in no lane is Lit too.
        let d = start(&p, kind, caller, "example-org/app", Some(5));
        assert_eq!(d.level, Some(Level::Auto), "no lane: {}", d.trace);
    }
}

#[test]
fn it_only_lowers_and_only_starts_of_new_work() {
    let p = policy();
    // A level below suggest stays where it is.
    let mut low = p.clone();
    low.levels.insert(K::SessionStart, Level::Observe);
    let d = start(
        &low,
        K::SessionStart,
        planner(),
        "example-org/night",
        Some(9),
    );
    assert_eq!(d.level, Some(Level::Observe));
    assert!(caps(&d).is_empty());
    // A start capped at click by its caller drops to suggest too.
    let local = Caller {
        actor: ActorKind::Local,
        channel: Channel::Socket,
        role: None,
    };
    let d = start(&p, K::SessionStart, local, "example-org/night", Some(2));
    assert_eq!(d.level, Some(Level::Suggest));
    // No count (not a start of new work, as decide_for leaves it): nothing is held.
    let d = start(&p, K::SessionStart, planner(), "example-org/night", None);
    assert_eq!(d.level, Some(Level::Auto));
    // Other kinds are not starts, whatever the count.
    let mut nudge = p.clone();
    nudge.levels.insert(K::NudgeContinue, Level::Auto);
    let d = start(
        &nudge,
        K::NudgeContinue,
        herdd(),
        "example-org/night",
        Some(9),
    );
    assert_eq!(d.level, Some(Level::Auto));
    // The owner's own request on the board is the click: not held.
    let d = start(
        &p,
        K::DispatchNext,
        owner_web(),
        "example-org/night",
        Some(9),
    );
    assert_eq!(d.as_, DecidedAs::Approved);
    assert!(caps(&d).is_empty(), "{}", d.trace);
    // An item forced Lit is Lit: not held.
    let holds = [herd_protocol::types::Hold {
        id: "force:owner".into(),
        source: "force".into(),
        reason: "hands off".into(),
        by: herd_protocol::types::WireActor {
            kind: "owner".into(),
            id: String::new(),
        },
        at: "2026-12-20T10:00:00.000Z".into(),
    }];
    let switches = switches();
    let d = decide(&DecideInput {
        kind: K::SessionStart,
        caller: planner(),
        subject: Subject {
            plan: Some("demo"),
            repo: Some("example-org/night"),
            item: Some(LaneItem {
                holds: &holds,
                ..item("example-org/night")
            }),
            switches: &switches,
            waiting: Some(9),
            ..Subject::default()
        },
        policy: Some(&p),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    });
    assert_eq!(d.level, Some(Level::Auto));
    // Without the table, no count holds anything.
    let mut none = p.clone();
    none.backpressure = None;
    let d = start(
        &none,
        K::SessionStart,
        planner(),
        "example-org/night",
        Some(9),
    );
    assert_eq!(d.level, Some(Level::Auto));
}

#[test]
fn a_queue_herd_could_not_read_holds_the_start() {
    let d = start(
        &policy(),
        K::DispatchNext,
        herdd(),
        "example-org/night",
        Some(WAITING_UNREAD),
    );
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        caps(&d)[0]["why"],
        "backpressure: herd could not read what waits for you, so a start in lane night (dark) \
         waits for you"
    );
    assert_eq!(caps(&d)[0]["waiting"], Value::Null);
}

/// A start herd approved by itself at `auto` that backpressure meets right before herd acts
/// goes back to waiting, and its card says why.
#[test]
fn a_start_herd_queued_goes_back_with_the_reason() {
    let p = policy();
    let then = start(&p, K::DispatchNext, herdd(), "example-org/night", Some(1));
    assert_eq!(then.level, Some(Level::Auto));
    let now = start(&p, K::DispatchNext, herdd(), "example-org/night", Some(3));
    let stored = Stored {
        approved_by: Some(ApprovedBy::Herd),
        level: then.level,
        trace: Some(&then.trace),
    };
    match at_intent(K::DispatchNext, &stored, &now) {
        herd_profile::policy::AtIntent::Back { reason, level, .. } => {
            assert_eq!(level, Some(Level::Suggest));
            assert_eq!(
                reason,
                "its level fell from auto to suggest before herd acted: backpressure: 3 wait \
                 for you, at least the 2 [backpressure] sets, so a start in lane night (dark) \
                 waits for you until fewer do"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_new_or_lower_number_applies_at_once_and_a_higher_one_or_none_waits() {
    let class = |from: &str, to: &str| classify("policy.toml", Some(from), to);
    let with = |n: u32| format!("{BASE}\n[backpressure]\nwaiting = {n}\n");
    assert_eq!(class(BASE, &with(5)), ChangeClass::Tighten);
    assert_eq!(class(&with(5), &with(3)), ChangeClass::Tighten);
    assert_eq!(class(&with(5), &with(5)), ChangeClass::Unchanged);
    assert_eq!(class(&with(3), &with(5)), ChangeClass::Guarded);
    assert_eq!(class(&with(3), BASE), ChangeClass::Guarded);
}

#[test]
fn the_card_says_each_change() {
    let p = |t: &str| parse_policy(&format!("{BASE}{t}")).unwrap();
    let none = p("");
    let three = p("[backpressure]\nwaiting = 3\n");
    let five = p("[backpressure]\nwaiting = 5\n");
    assert_eq!(
        policy_changes(&none, &three),
        ["adds backpressure: once 3 wait for you, starts in dim and dark lanes wait too"]
    );
    assert_eq!(
        policy_changes(&three, &five),
        ["raises backpressure from 3 to 5 waiting for you"]
    );
    assert_eq!(
        policy_changes(&five, &three),
        ["lowers backpressure from 5 to 3 waiting for you"]
    );
    assert_eq!(
        policy_changes(&three, &none),
        ["removes backpressure (it held starts in dim and dark lanes once 3 waited for you)"]
    );
}
