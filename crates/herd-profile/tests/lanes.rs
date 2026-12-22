//! Lanes (profile.md section 3, "Lanes"): the table, which lane an item is in, step 3 of
//! `decide()` for a switch, the trace, and what a change of the table needs.

use herd_profile::ack::{classify, ChangeClass};
use herd_profile::diff::policy_changes;
use herd_profile::files::{parse_policy, LaneItem, PolicyToml};
use herd_profile::paths::LanePr;
use herd_profile::policy::{
    decide, standing, Caller, DecideInput, DecidedAs, Decision, GrantView, Subject, SwitchView,
};
use herd_protocol::{ActorKind, Channel, CommandKind, DoneRule, Level, Light};
use serde_json::{json, Value};

use CommandKind as K;

/// Two lanes: `docs` is the items of one repository, `research` every research item.
const LANES: &str = r#"schema = 0

[levels]
"nudge.continue" = "suggest"
"session.wake" = "click"
"merge" = "suggest"

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto", "session.wake" = "auto", "merge" = "click" }
max_hours = 8

[[lane]]
name = "research"
match = { kind = "research" }
dark = { "nudge.continue" = "auto" }
max_hours = 12
"#;

fn lanes() -> PolicyToml {
    parse_policy(LANES).expect("the lanes parse and are valid")
}

fn herdd() -> Caller {
    Caller {
        actor: ActorKind::Herdd,
        channel: Channel::Internal,
        role: None,
    }
}

/// A hold as herdd hands it to `decide()`.
fn held(id: &str, source: &str, reason: &str) -> herd_protocol::types::Hold {
    herd_protocol::types::Hold {
        id: id.into(),
        source: source.into(),
        reason: reason.into(),
        by: herd_protocol::types::WireActor {
            kind: "session".into(),
            id: "s_1".into(),
        },
        at: "2026-12-19T10:00:00.000Z".into(),
    }
}

fn docs_item() -> LaneItem<'static> {
    LaneItem {
        plan: "demo",
        repo: Some("example-org/docs"),
        done_rule: DoneRule::PrMerged,
        holds: &[],
        holds_unread: false,
        pr: None,
    }
}

fn research_item() -> LaneItem<'static> {
    LaneItem {
        plan: "demo",
        repo: None,
        done_rule: DoneRule::ReportAccepted,
        holds: &[],
        holds_unread: false,
        pr: None,
    }
}

fn other_item() -> LaneItem<'static> {
    LaneItem {
        plan: "demo",
        repo: Some("example-org/app"),
        done_rule: DoneRule::PrMerged,
        holds: &[],
        holds_unread: false,
        pr: None,
    }
}

fn switch(lane: &str, light: Light, kinds: &[CommandKind]) -> SwitchView {
    SwitchView {
        id: format!("g_{lane}_{light}"),
        lane: lane.to_string(),
        light,
        kinds: kinds.to_vec(),
        level: Level::Auto,
    }
}

fn run(
    policy: &PolicyToml,
    kind: CommandKind,
    item: Option<LaneItem<'_>>,
    switches: &[SwitchView],
) -> Decision {
    decide(&DecideInput {
        kind,
        caller: herdd(),
        subject: Subject {
            plan: item.map(|i| i.plan),
            repo: item.and_then(|i| i.repo),
            item,
            switches,
            ..Subject::default()
        },
        policy: Some(policy),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    })
}

fn lane_layer(d: &Decision) -> Value {
    d.trace
        .as_array()
        .and_then(|t| t.iter().find(|l| l["layer"] == "lane"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// The "Why" of lanes: herd knows no lane until the owner writes one.
#[test]
fn a_lane_table_parses() {
    let p = parse_policy(
        "schema = 0\n[[lane]]\nname = \"docs\"\nmax_hours = 8\ndark = { \"nudge.continue\" = \"auto\" }\n",
    );
    assert!(p.is_ok(), "{p:?}");
    let p = lanes();
    assert_eq!(p.lane.len(), 2);
    assert_eq!(p.lane[0].name, "docs");
    assert_eq!(p.lane[0].max_hours, 8);
    assert_eq!(
        p.lane[0].table(Light::Dark).get(&K::NudgeContinue),
        Some(&Level::Auto)
    );
    assert_eq!(
        p.lane[0].table(Light::Dim).get(&K::NudgeContinue),
        Some(&Level::Click)
    );
}

#[test]
fn an_item_is_in_the_first_lane_that_matches_it() {
    let p = lanes();
    assert_eq!(
        p.lane_of(&docs_item()).map(|l| l.name.as_str()),
        Some("docs")
    );
    assert_eq!(
        p.lane_of(&research_item()).map(|l| l.name.as_str()),
        Some("research")
    );
    assert_eq!(p.lane_of(&other_item()), None);
    // A research item of the docs repository fits both: the first in file order wins.
    let both = LaneItem {
        done_rule: DoneRule::ReportAccepted,
        ..docs_item()
    };
    assert_eq!(p.lane_of(&both).map(|l| l.name.as_str()), Some("docs"));
    // A lane with no match takes every item it is reached by.
    let all = parse_policy(
        "schema = 0\n[[lane]]\nname = \"all\"\nmax_hours = 1\ndark = { \"nudge.continue\" = \"auto\" }\n",
    )
    .unwrap();
    assert_eq!(
        all.lane_of(&other_item()).map(|l| l.name.as_str()),
        Some("all")
    );
}

/// What a change to an item does to its lane: only landing in a lane it was not in counts
/// as entering one. herdd forces such an item Lit unless the owner made the change.
#[test]
fn an_item_enters_a_lane_only_when_it_lands_in_another_one() {
    let p = lanes();
    let entered = |before: &LaneItem<'_>, after: &LaneItem<'_>| {
        p.lane_entered(before, after)
            .map(|(from, to)| (from.map(|l| l.name.clone()), to.name.clone()))
    };
    // From no lane into one, and from one lane into another.
    assert_eq!(
        entered(&other_item(), &docs_item()),
        Some((None, "docs".to_string()))
    );
    let research_docs = LaneItem {
        repo: Some("example-org/docs"),
        ..research_item()
    };
    assert_eq!(
        entered(&research_item(), &research_docs),
        Some((Some("research".to_string()), "docs".to_string()))
    );
    // The same lane, or out of every lane (always Lit): nothing is entered.
    assert_eq!(entered(&docs_item(), &docs_item()), None);
    assert_eq!(entered(&docs_item(), &other_item()), None);
    let moved = LaneItem {
        repo: Some("example-org/app"),
        ..research_item()
    };
    assert_eq!(entered(&research_item(), &moved), None);
    // Without a lane there is nothing to enter.
    assert_eq!(
        PolicyToml::default().lane_entered(&other_item(), &docs_item()),
        None
    );
}

// ------------------------------------------------------------------ step 3

/// An away window and a switch at once: the higher level wins, and the lane layer says what
/// the switch itself gives, so the trace never credits it with a level it did not give.
#[test]
fn the_lane_layer_says_what_the_switch_gave_when_another_grant_gave_more() {
    let p = lanes();
    let away = |level| {
        [GrantView {
            kinds: vec![K::NudgeContinue],
            level,
            plan: None,
            repo: None,
        }]
    };
    let with = |grants: &[GrantView], switches: &[SwitchView]| {
        decide(&DecideInput {
            kind: K::NudgeContinue,
            caller: herdd(),
            subject: Subject {
                plan: Some("demo"),
                repo: Some("example-org/docs"),
                item: Some(docs_item()),
                switches,
                ..Subject::default()
            },
            policy: Some(&p),
            public_auto: false,
            grants,
            paused: false,
            cap_used: None,
        })
    };
    // The window gives auto, the dim switch click: auto stands, and the layer says so.
    let dim = [switch("docs", Light::Dim, &[K::NudgeContinue])];
    let d = with(&away(Level::Auto), &dim);
    assert_eq!(d.level, Some(Level::Auto));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "dim", "grant": "g_docs_dim",
               "gives": "click", "level": "auto"})
    );
    // Both give auto: the switch raised nothing.
    let dark = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let d = with(&away(Level::Auto), &dark);
    assert_eq!(d.level, Some(Level::Auto));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "dark", "grant": "g_docs_dark",
               "gives": "auto", "level": "auto"})
    );
    // The window gives click, the dark switch auto: the switch raised it.
    let d = with(&away(Level::Click), &dark);
    assert_eq!(d.level, Some(Level::Auto));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "dark", "grant": "g_docs_dark",
               "level": "auto"})
    );
    // An item forced Lit still gets the window: an away window is not a lane's light.
    let hands_off = [held("force:owner", "force", "hands off")];
    let forced = LaneItem {
        holds: &hands_off,
        ..docs_item()
    };
    let d = decide(&DecideInput {
        kind: K::NudgeContinue,
        caller: herdd(),
        subject: Subject {
            plan: Some("demo"),
            repo: Some("example-org/docs"),
            item: Some(forced),
            switches: &dark,
            ..Subject::default()
        },
        policy: Some(&p),
        public_auto: false,
        grants: &away(Level::Click),
        paused: false,
        cap_used: None,
    });
    assert_eq!(d.level, Some(Level::Click));
}

#[test]
fn step_3_an_item_in_the_switched_lane_is_raised() {
    let p = lanes();
    let dark = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let d = run(&p, K::NudgeContinue, Some(docs_item()), &dark);
    assert_eq!(d.level, Some(Level::Auto));
    assert_eq!(d.as_, DecidedAs::Approved);
    // The trace names the lane, the light and the grant.
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "dark",
               "grant": "g_docs_dark", "level": "auto"})
    );
}

#[test]
fn step_3_an_item_in_another_lane_is_not_raised() {
    let p = lanes();
    let dark = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let d = run(&p, K::NudgeContinue, Some(research_item()), &dark);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(d.as_, DecidedAs::Suggested);
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "research", "light": "lit"})
    );
}

#[test]
fn step_3_an_item_in_no_lane_is_not_raised() {
    let p = lanes();
    let dark = [
        switch("docs", Light::Dark, &[K::NudgeContinue]),
        switch("research", Light::Dark, &[K::NudgeContinue]),
    ];
    let d = run(&p, K::NudgeContinue, Some(other_item()), &dark);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(d.as_, DecidedAs::Suggested);
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": null, "light": "lit", "why": "the item is in no lane"})
    );
    // Forced Lit as well, such as by a breaker that tripped as it left its lane: the layer
    // still lists what holds it.
    let holds = [held(
        "breaker",
        "breaker",
        "breaker on pr.out_of_scope: example-org/app#12 changes src/main.rs",
    )];
    let forced = LaneItem {
        holds: &holds,
        ..other_item()
    };
    let d = run(&p, K::NudgeContinue, Some(forced), &dark);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": null, "light": "lit", "why": "the item is in no lane",
               "holds": holds})
    );
    // A command about no item at all: no lane either.
    let d = run(&p, K::NudgeContinue, None, &dark);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": null, "light": "lit",
               "why": "the command names no item"})
    );
}

/// An item is forced Lit while it has at least one hold, whatever made it. If one kind of
/// hold did not count, or the layer showed only the first, a switch would reach an item
/// that something still holds, or the owner would read less than what holds it.
#[test]
fn step_3_an_item_forced_lit_is_not_raised() {
    let p = lanes();
    let dark = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let moved = held(
        "move",
        "move",
        "moved into lane docs when its repository changed",
    );
    let asked = held("force:session:s_1", "force", "the worker asked a question");
    for holds in [
        vec![asked.clone()],
        vec![moved.clone()],
        vec![moved.clone(), asked.clone()],
    ] {
        let forced = LaneItem {
            holds: &holds,
            ..docs_item()
        };
        let d = run(&p, K::NudgeContinue, Some(forced), &dark);
        assert_eq!(d.level, Some(Level::Suggest));
        assert_eq!(d.as_, DecidedAs::Suggested);
        // The layer lists every hold: what made it, why, who and when.
        assert_eq!(
            lane_layer(&d),
            json!({"layer": "lane", "lane": "docs", "light": "lit", "holds": holds})
        );
        let st = standing(&p, &forced, &dark);
        assert_eq!(st.light(), "lit");
        assert!(st.forced);
        assert_eq!(st.holds, &holds[..]);
    }
    assert_eq!(
        serde_json::to_value(&asked).unwrap(),
        json!({"id": "force:session:s_1", "source": "force",
               "reason": "the worker asked a question",
               "by": {"kind": "session", "id": "s_1"}, "at": "2026-12-19T10:00:00.000Z"})
    );
    // Holds that could not be read count as one: the item stays Lit, and the layer says why.
    let unread = LaneItem {
        holds_unread: true,
        ..docs_item()
    };
    let d = run(&p, K::NudgeContinue, Some(unread), &dark);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "lit",
               "why": herd_profile::policy::HOLDS_UNREAD})
    );
    assert!(standing(&p, &unread, &dark).forced);
    // The same item with no hold: dark.
    let st = standing(&p, &docs_item(), &dark);
    assert_eq!(st.light(), "dark");
    assert!(!st.forced);
}

#[test]
fn step_3_off_and_observe_still_win() {
    for (file, want, as_) in [
        (Level::Off, Level::Off, DecidedAs::Refused("level_off")),
        (Level::Observe, Level::Observe, DecidedAs::Observed),
    ] {
        let mut p = lanes();
        p.levels.insert(K::NudgeContinue, file);
        let dark = [switch("docs", Light::Dark, &[K::NudgeContinue])];
        let d = run(&p, K::NudgeContinue, Some(docs_item()), &dark);
        assert_eq!(d.level, Some(want), "{file}");
        assert_eq!(d.as_, as_, "{file}");
        assert_eq!(
            lane_layer(&d),
            json!({"layer": "lane", "lane": "docs", "light": "dark", "grant": "g_docs_dark",
                   "ignored": format!("the file sets {file}")}),
        );
    }
}

#[test]
fn a_switch_raises_only_what_its_light_holds_and_never_past_a_ceiling() {
    let p = lanes();
    // Dim raises the nudge to click only: it still waits, now with a button.
    let dim = [switch("docs", Light::Dim, &[K::NudgeContinue])];
    let d = run(&p, K::NudgeContinue, Some(docs_item()), &dim);
    assert_eq!(d.level, Some(Level::Click));
    assert_eq!(d.as_, DecidedAs::Suggested);
    // A kind the dim table does not hold stays where the file put it.
    let d = run(&p, K::SessionWake, Some(docs_item()), &dim);
    assert_eq!(d.level, Some(Level::Click));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "dim", "grant": "g_docs_dim",
               "none": true})
    );
    // A switch that names fewer kinds than the table raises only those.
    let narrow = [switch("docs", Light::Dark, &[K::SessionWake])];
    let d = run(&p, K::NudgeContinue, Some(docs_item()), &narrow);
    assert_eq!(d.level, Some(Level::Suggest));
    let d = run(&p, K::SessionWake, Some(docs_item()), &narrow);
    assert_eq!(d.level, Some(Level::Auto));
    // The switch's own level bounds it.
    let mut low = switch("docs", Light::Dark, &[K::NudgeContinue]);
    low.level = Level::Click;
    let d = run(&p, K::NudgeContinue, Some(docs_item()), &[low]);
    assert_eq!(d.level, Some(Level::Click));
    // Merge is raised to click and no further (the table cannot say more, step 4 holds it).
    let dark = [switch("docs", Light::Dark, &[K::Merge])];
    let d = run(&p, K::Merge, Some(docs_item()), &dark);
    assert_eq!(d.level, Some(Level::Click));
    // Dim and dark at once: the darker one shows, and each kind gets its best.
    let both = [
        switch("docs", Light::Dim, &[K::NudgeContinue]),
        switch("docs", Light::Dark, &[K::NudgeContinue]),
    ];
    let d = run(&p, K::NudgeContinue, Some(docs_item()), &both);
    assert_eq!(d.level, Some(Level::Auto));
    assert_eq!(standing(&p, &docs_item(), &both).light(), "dark");
}

#[test]
fn a_switch_follows_the_acknowledged_table() {
    // The grant was made while dark held the nudge; the table no longer does.
    let mut p = lanes();
    p.lane[0].dark.remove(&K::NudgeContinue);
    let dark = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let d = run(&p, K::NudgeContinue, Some(docs_item()), &dark);
    assert_eq!(d.level, Some(Level::Suggest));
    // A switch of a lane the file no longer has reaches nothing.
    let gone = [switch("gone", Light::Dark, &[K::NudgeContinue])];
    let d = run(&p, K::SessionWake, Some(docs_item()), &gone);
    assert_eq!(d.level, Some(Level::Click));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "lit"})
    );
}

#[test]
fn a_switch_is_not_a_plain_grant_and_does_not_lift_the_deny_list() {
    let mut p = lanes();
    p.deny.repos.push("example-org/docs".into());
    let dark = [switch("docs", Light::Dark, &[K::Merge])];
    let d = run(&p, K::Merge, Some(docs_item()), &dark);
    assert_eq!(d.as_, DecidedAs::Refused("deny_list"), "{}", d.trace);
}

#[test]
fn without_a_lane_the_trace_has_no_lane_layer() {
    // A policy with no [[lane]] decides and traces as it always did, switch or not.
    let p = PolicyToml {
        levels: [(K::NudgeContinue, Level::Suggest)].into_iter().collect(),
        ..PolicyToml::default()
    };
    let dark = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let with = run(&p, K::NudgeContinue, Some(docs_item()), &dark);
    let without = decide(&DecideInput {
        kind: K::NudgeContinue,
        caller: herdd(),
        subject: Subject {
            plan: Some("demo"),
            repo: Some("example-org/docs"),
            ..Subject::default()
        },
        policy: Some(&p),
        public_auto: false,
        grants: &[] as &[GrantView],
        paused: false,
        cap_used: None,
    });
    assert_eq!(with, without);
    assert_eq!(lane_layer(&with), Value::Null);
    assert_eq!(with.level, Some(Level::Suggest));
}

// ------------------------------------------------------------------ validation

fn errors(text: &str) -> Vec<(String, String)> {
    match parse_policy(text) {
        Ok(_) => Vec::new(),
        Err(e) => e
            .into_iter()
            .map(|e| (e.key.unwrap_or_default(), e.message))
            .collect(),
    }
}

#[test]
fn a_bad_lane_is_refused_with_its_key() {
    let lane = |body: &str| format!("schema = 0\n[[lane]]\n{body}\n");
    // No max_hours: a switch must have an end.
    let e = errors(&lane("name = \"a\""));
    assert!(e.iter().any(|(_, m)| m.contains("max_hours")), "{e:?}");
    let e = errors(&lane("name = \"a\"\nmax_hours = 0"));
    assert!(e.iter().any(|(k, _)| k == "lane[0].max_hours"), "{e:?}");
    let e = errors(&lane("name = \"Not A Name\"\nmax_hours = 1"));
    assert!(e.iter().any(|(k, _)| k == "lane[0].name"), "{e:?}");
    // Two lanes of one name.
    let e = errors(
        "schema = 0\n[[lane]]\nname = \"a\"\nmax_hours = 1\n[[lane]]\nname = \"a\"\nmax_hours = 1\n",
    );
    assert!(e.iter().any(|(k, _)| k == "lane[1].name"), "{e:?}");
    // A light only raises: off, observe and suggest are not levels of a table.
    let e = errors(&lane(
        "name = \"a\"\nmax_hours = 1\ndark = { \"nudge.continue\" = \"suggest\" }",
    ));
    assert!(
        e.iter()
            .any(|(k, _)| k == "lane[0].dark.\"nudge.continue\""),
        "{e:?}"
    );
    // Merge never goes above click, in a lane either.
    let e = errors(&lane(
        "name = \"a\"\nmax_hours = 1\ndark = { \"merge\" = \"auto\" }",
    ));
    assert!(
        e.iter().any(|(k, _)| k == "lane[0].dark.\"merge\""),
        "{e:?}"
    );
    // A kind without a level cannot be raised.
    let e = errors(&lane(
        "name = \"a\"\nmax_hours = 1\ndark = { \"item.report\" = \"auto\" }",
    ));
    assert!(!e.is_empty(), "{e:?}");
    let e = errors(&lane(
        "name = \"a\"\nmax_hours = 1\nmatch = { kind = \"epic\" }",
    ));
    assert!(e.iter().any(|(k, _)| k == "lane[0].match.kind"), "{e:?}");
    // A key herd does not know is an error, not ignored.
    let e = errors(&lane("name = \"a\"\nmax_hours = 1\nsandbox = \"strict\""));
    assert!(!e.is_empty(), "{e:?}");
}

#[test]
fn a_lane_problem_is_found_on_its_line() {
    use herd_profile::files::key_line;
    let text = "schema = 0\n\n[[lane]]\nname = \"a\"\nmax_hours = 2\n\n[[lane]]\nname = \"b\"\n\
                dark = { \"nudge.continue\" = \"suggest\" }\nmax_hours = 0\n";
    let e = errors(text);
    assert!(e.iter().any(|(k, _)| k == "lane[1].max_hours"), "{e:?}");
    assert_eq!(key_line(text, "lane[1].max_hours"), Some(10));
    assert_eq!(key_line(text, "lane[0].max_hours"), Some(5));
    assert_eq!(key_line(text, "lane[1].dark.\"nudge.continue\""), Some(9));
    assert_eq!(key_line(text, "lane[1].name"), Some(8));
    assert_eq!(key_line(text, "lane[2].name"), None);
}

// ------------------------------------------------------------------ what a change needs

fn class(after: &str) -> ChangeClass {
    classify("policy.toml", Some(LANES), after)
}

#[test]
fn a_narrower_lane_tightens() {
    // A kind leaves a table.
    let t = LANES.replace(
        "dark = { \"nudge.continue\" = \"auto\", \"session.wake\" = \"auto\", \"merge\" = \"click\" }",
        "dark = { \"nudge.continue\" = \"auto\", \"merge\" = \"click\" }",
    );
    assert_ne!(t, LANES);
    assert_eq!(class(&t), ChangeClass::Tighten);
    // A lower level in a table.
    let t = LANES.replace(
        "dark = { \"nudge.continue\" = \"auto\", \"session.wake\"",
        "dark = { \"nudge.continue\" = \"click\", \"session.wake\"",
    );
    assert_ne!(t, LANES);
    assert_eq!(class(&t), ChangeClass::Tighten);
    // A shorter longest switch.
    let t = LANES.replace("max_hours = 8", "max_hours = 2");
    assert_eq!(class(&t), ChangeClass::Tighten);
    // The last lane removed: its items are in no lane now, so always Lit.
    let t = LANES
        .split("[[lane]]\nname = \"research\"")
        .next()
        .unwrap()
        .to_string();
    assert_eq!(parse_policy(&t).unwrap().lane.len(), 1);
    assert_eq!(class(&t), ChangeClass::Tighten);
}

#[test]
fn a_wider_lane_waits_for_the_owner() {
    // A new kind in a table.
    let t = LANES.replace(
        "dim = { \"nudge.continue\" = \"click\" }",
        "dim = { \"nudge.continue\" = \"click\", \"session.wake\" = \"auto\" }",
    );
    assert_ne!(t, LANES);
    assert_eq!(class(&t), ChangeClass::Guarded);
    // A higher level.
    let t = LANES.replace(
        "dim = { \"nudge.continue\" = \"click\" }",
        "dim = { \"nudge.continue\" = \"auto\" }",
    );
    assert_eq!(class(&t), ChangeClass::Guarded);
    // A longer switch.
    let t = LANES.replace("max_hours = 8", "max_hours = 24");
    assert_eq!(class(&t), ChangeClass::Guarded);
    // A new lane.
    let t = format!(
        "{LANES}\n[[lane]]\nname = \"rest\"\ndark = {{ \"nudge.continue\" = \"auto\" }}\nmax_hours = 1\n"
    );
    assert_eq!(class(&t), ChangeClass::Guarded);
    // What a lane covers: other items come under its switch.
    let t = LANES.replace("example-org/docs", "example-org/app");
    assert_eq!(class(&t), ChangeClass::Guarded);
    // The first lane removed: its items may now fall into the next lane.
    let t = LANES.replace(
        "[[lane]]\nname = \"docs\"\nmatch = { repo = \"example-org/docs\" }\ndim = { \"nudge.continue\" = \"click\" }\ndark = { \"nudge.continue\" = \"auto\", \"session.wake\" = \"auto\", \"merge\" = \"click\" }\nmax_hours = 8\n",
        "",
    );
    assert_eq!(parse_policy(&t).unwrap().lane.len(), 1);
    assert_eq!(class(&t), ChangeClass::Guarded);
    // The first lane at all, over a file that had none.
    let none = "schema = 0\n";
    let one = "schema = 0\n[[lane]]\nname = \"a\"\nmax_hours = 1\ndark = { \"nudge.continue\" = \"auto\" }\n";
    assert_eq!(
        classify("policy.toml", Some(none), one),
        ChangeClass::Guarded
    );
    assert_eq!(
        classify("policy.toml", Some(one), none),
        ChangeClass::Tighten
    );
}

#[test]
fn a_lanes_sandbox_waits_to_go_off_and_comes_back_on_at_once() {
    assert!(lanes().lane.iter().all(|l| l.sandbox), "on by default");
    let off = LANES.replace("max_hours = 8", "max_hours = 8\nsandbox = false");
    assert!(!parse_policy(&off).unwrap().lane[0].sandbox);
    assert_eq!(class(&off), ChangeClass::Guarded);
    assert_eq!(
        classify("policy.toml", Some(&off), LANES),
        ChangeClass::Tighten
    );
    assert_eq!(
        policy_changes(&lanes(), &parse_policy(&off).unwrap()),
        [
            "starts the sessions of lane docs without their sandbox while it is dim or dark: no \
          sandbox settings, no token of their own"
        ]
    );
    assert_eq!(
        policy_changes(&parse_policy(&off).unwrap(), &lanes()),
        ["starts the sessions of lane docs in their sandbox again while it is dim or dark"]
    );
    // Writing the default out changes nothing.
    let on = LANES.replace("max_hours = 8", "max_hours = 8\nsandbox = true");
    assert_eq!(class(&on), ChangeClass::Free);
}

#[test]
fn a_lane_change_is_said_in_a_sentence() {
    let before = lanes();
    let after = parse_policy(&LANES.replace("max_hours = 8", "max_hours = 24")).unwrap();
    let said = policy_changes(&before, &after);
    assert!(
        said.iter()
            .any(|s| s.contains("lane docs") && s.contains("8") && s.contains("24")),
        "{said:?}"
    );
    let none = parse_policy("schema = 0\n").unwrap();
    let said = policy_changes(&none, &before);
    assert!(
        said.iter().any(|s| s.contains("adds lane docs")),
        "{said:?}"
    );
    assert!(
        said.iter().any(|s| s.contains("adds lane research")),
        "{said:?}"
    );
    // A lane removed from before another one hands its items on, and the card says so; the
    // last lane's items fall to none.
    let (docs, research) = LANES.split_at(LANES.find("[[lane]]\nname = \"research\"").unwrap());
    let head = &docs[..docs.find("[[lane]]").unwrap()];
    let said = policy_changes(
        &before,
        &parse_policy(&format!("{head}{research}")).unwrap(),
    );
    assert_eq!(
        said,
        ["removes lane docs: its items fall to the next lane that matches them, if one does"]
    );
    let said = policy_changes(&before, &parse_policy(docs).unwrap());
    assert_eq!(said, ["removes lane research"]);
}

// ------------------------------------------------------------------ lanes and dispatch

/// A lane whose dark table raises `dispatch.next`, with and without a `[dispatch]` table.
fn dispatch_lane(dispatch: &str) -> PolicyToml {
    parse_policy(&format!(
        "schema = 0\n{dispatch}\n[[lane]]\nname = \"docs\"\n\
         match = {{ repo = \"example-org/docs\" }}\n\
         dark = {{ \"dispatch.next\" = \"auto\" }}\nmax_hours = 8\n"
    ))
    .unwrap_or_else(|e| panic!("{e:?}"))
}

/// A switch raises in step 3 and the two ceilings of `dispatch.next` hold in step 4
/// (profile.md section 3). If the lane step ran after the ceilings, or a switch counted as
/// the owner's click, a dark lane would start workers with no `[dispatch]` limit and for
/// items no watched merge led to.
#[test]
fn a_switch_that_raises_dispatch_next_is_still_held_by_the_dispatch_ceilings() {
    use DecidedAs::*;
    let dark = [switch("docs", Light::Dark, &[K::DispatchNext])];
    let ask = |policy: &PolicyToml, item: LaneItem<'_>, bare: bool| {
        decide(&DecideInput {
            kind: K::DispatchNext,
            caller: herdd(),
            subject: Subject {
                plan: Some(item.plan),
                repo: item.repo,
                item: Some(item),
                switches: &dark,
                bare,
                ..Subject::default()
            },
            policy: Some(policy),
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        })
    };
    let layers = |d: &Decision| -> Vec<String> {
        d.trace
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["layer"].as_str().unwrap().to_string())
            .collect()
    };
    let caps = |d: &Decision| -> Vec<String> {
        d.trace
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| l["layer"] == "cap")
            .map(|l| l["why"].as_str().unwrap().to_string())
            .collect()
    };

    // The switch raises it to auto, and with no `[dispatch]` table the first ceiling takes
    // it back to click. The lane's line comes after `grants` and before the ceiling's.
    let d = ask(&dispatch_lane(""), docs_item(), false);
    assert_eq!((d.as_, d.level), (Suggested, Some(Level::Click)));
    assert_eq!(lane_layer(&d)["level"], "auto", "{}", d.trace);
    assert_eq!(
        layers(&d),
        ["compiled", "profile", "grants", "lane", "cap", "pause"]
    );
    assert!(caps(&d)[0].contains("no [dispatch] table"), "{}", d.trace);
    // A table without `max_workers` is no better.
    let d = ask(&dispatch_lane("[dispatch]"), docs_item(), false);
    assert_eq!((d.as_, d.level), (Suggested, Some(Level::Click)));
    assert!(caps(&d)[0].contains("sets no max_workers"), "{}", d.trace);

    // With `max_workers`, an item a watched merge led to starts under the switch...
    let limited = dispatch_lane("[dispatch]\nmax_workers = 2");
    let d = ask(&limited, docs_item(), false);
    assert_eq!((d.as_, d.level), (Approved, Some(Level::Auto)));
    assert_eq!(
        layers(&d),
        ["compiled", "profile", "grants", "lane", "pause"]
    );
    // ...and one no watched merge led to is held by the second ceiling.
    let d = ask(&limited, docs_item(), true);
    assert_eq!((d.as_, d.level), (Suggested, Some(Level::Click)));
    assert_eq!(lane_layer(&d)["level"], "auto", "{}", d.trace);
    assert_eq!(caps(&d).len(), 1, "{}", d.trace);
    assert!(caps(&d)[0].contains("depends on"), "{}", d.trace);
    // Both ceilings hold at once, each with its line.
    let d = ask(&dispatch_lane(""), docs_item(), true);
    assert_eq!((d.as_, d.level), (Suggested, Some(Level::Click)));
    assert_eq!(caps(&d).len(), 2, "{}", d.trace);

    // Outside the lane, and for an item that is forced Lit, the switch raises nothing: the
    // level is the file's, and there is nothing for a ceiling to hold.
    let hold = [held("force:owner", "force", "a look")];
    let forced = LaneItem {
        holds: &hold,
        ..docs_item()
    };
    for item in [other_item(), forced] {
        let d = ask(&limited, item, false);
        assert_eq!((d.as_, d.level), (Suggested, Some(Level::Suggest)));
        assert!(caps(&d).is_empty(), "{}", d.trace);
    }
}

/// `[dispatch]` and `[[lane]]` are both read from one `policy.toml`, and the example profile
/// shows each in comments. With both taken out of their comments the file must still be a
/// valid policy: a key of one table read as part of the other would fail here.
#[test]
fn the_example_policy_takes_dispatch_and_a_lane_together() {
    let root = herd_testkit::workspace_root();
    let example = std::fs::read_to_string(root.join("profiles/example/policy.toml")).unwrap();
    let lane: String = example
        .lines()
        .skip_while(|l| *l != "# [[lane]]")
        .map(|l| format!("{}\n", l.trim_start_matches('#').trim_start()))
        .collect();
    let with_dispatch = example
        .replace("# [dispatch]", "[dispatch]")
        .replace("# max_workers", "max_workers");
    let p = parse_policy(&format!("{with_dispatch}\n{lane}")).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(p.dispatch.map(|d| d.max_workers), Some(2));
    assert_eq!(p.lane.len(), 1);
    assert_eq!(p.lane[0].name, "docs");
    // The tables in the other order read the same: neither swallows a key of the other.
    let (head, dispatch) = with_dispatch.split_once("[dispatch]").unwrap();
    let (dispatch, rest) = dispatch.split_once("[deny]").unwrap();
    let moved = format!("{head}[deny]{rest}\n{lane}\n[dispatch]{dispatch}");
    assert_eq!(parse_policy(&moved).unwrap_or_else(|e| panic!("{e:?}")), p);
}

// ------------------------------------------------------------------ the examples of the docs

fn fenced_after(text: &str, heading: &str) -> String {
    let after = text
        .split(heading)
        .nth(1)
        .unwrap_or_else(|| panic!("no {heading}"));
    let block = after.split("```").nth(1).expect("a fenced block");
    // The fence's language, when it names one, is the rest of its line.
    block.split_once('\n').expect("a block").1.to_string()
}

#[test]
fn the_lane_examples_of_the_docs_and_the_example_profile_parse() {
    let root = herd_testkit::workspace_root();
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
    // profile.md section 3, "Lanes".
    let block = fenced_after(&read("docs/reference/profile.md"), "\n### Lanes\n");
    let p = parse_policy(&format!("schema = 0\n{block}")).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        p.lane.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
        ["docs", "research"]
    );
    // configuring.md, "Lanes".
    let block = fenced_after(&read("docs/guide/configuring.md"), "\n### Lanes\n");
    let p = parse_policy(&format!("schema = 0\n{block}")).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(p.lane.len(), 1);
    assert_eq!(p.lane[0].max_hours, 8);
    // The hard stops configuring.md shows are the ones the example profile ships.
    let block = fenced_after(
        &read("docs/guide/configuring.md"),
        "List them as hard stops:\n",
    );
    let shown = parse_policy(&format!("schema = 0\n{block}")).unwrap_or_else(|e| panic!("{e:?}"));
    let shipped = parse_policy(&read("profiles/example/policy.toml")).unwrap();
    assert!(!shipped.hard_stops.paths.is_empty());
    assert_eq!(shown.hard_stops.paths, shipped.hard_stops.paths);
    // The example profile ships no lane (a build with an untouched profile behaves as
    // before), and the lane it shows in comments is a valid one.
    let example = read("profiles/example/policy.toml");
    assert!(parse_policy(&example).unwrap().lane.is_empty());
    let shown: String = example
        .lines()
        .skip_while(|l| *l != "# [[lane]]")
        .map(|l| format!("{}\n", l.trim_start_matches('#').trim_start()))
        .collect();
    let p = parse_policy(&format!("{example}\n{shown}")).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(p.lane.len(), 1);
    assert_eq!(p.lane[0].name, "docs");
    assert_eq!(p.lane[0].match_.repo.as_deref(), Some("example-org/docs"));
    // The preset and the schedule it shows in comments name that lane.
    let night = p.preset("night").expect("a night preset");
    assert_eq!(night, [("docs", herd_protocol::LaneLight::Dark)]);
    assert!(p.presets.0["night"].length().is_some());
    assert!(p.lane[0].schedule.is_some());
}

// ------------------------------------------------------------------ paths, bands, hard stops

/// A lane of the docs folder with a risk band, and one for everything else in the repository.
const PATHS: &str = r#"schema = 0

[levels]
"nudge.continue" = "suggest"

[hard_stops]
paths = ["AGENTS.md", "CLAUDE.md", ".claude/**", ".github/**", "*.tf", "helm/**"]

[[lane]]
name = "docs"
match = { repo = "example-org/app", paths = ["docs/**", "*.md"] }
dark = { "nudge.continue" = "auto" }
max_hours = 8
max_risk = 40

[[lane]]
name = "app"
match = { repo = "example-org/app" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

fn paths_policy() -> PolicyToml {
    parse_policy(PATHS).expect("the lanes on paths parse")
}

/// `example-org/app#12` read in full with these files and labels.
fn pr(files: &[&str], labels: &[&str]) -> LanePr {
    LanePr {
        name: "example-org/app#12".into(),
        head: "9f2c1ab0000000000000000000000000000000aa".into(),
        files: Some(files.iter().map(|f| f.to_string()).collect()),
        files_total: files.len() as u64,
        labels: Some(labels.iter().map(|l| l.to_string()).collect()),
        lines: Some(12),
        full: true,
    }
}

fn app_item(pr: Option<&LanePr>) -> LaneItem<'_> {
    LaneItem {
        repo: Some("example-org/app"),
        pr,
        ..docs_item()
    }
}

/// A lane on paths narrows the lane it would otherwise be: it takes an item only while
/// every file its pull request changes is inside the globs, and only when herd read every
/// one of them. If it took an item with one file outside, a switch of the docs lane would
/// reach code; if it took an item whose files herd doesn't know, it would reach work no
/// pull request shows yet.
#[test]
fn a_lane_on_paths_takes_an_item_only_while_its_pull_request_stays_inside_them() {
    let p = paths_policy();
    let docs = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let inside = pr(
        &["docs/guide.md", "README.md", "crates/app/NOTES.md"],
        &["risk:10"],
    );
    let d = run(&p, K::NudgeContinue, Some(app_item(Some(&inside))), &docs);
    assert_eq!(d.level, Some(Level::Auto));
    assert_eq!(lane_layer(&d)["lane"], "docs");
    // One file outside: the item is in the next lane, which is not switched.
    let outside = pr(&["docs/guide.md", "src/main.rs"], &["risk:10"]);
    let d = run(&p, K::NudgeContinue, Some(app_item(Some(&outside))), &docs);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "app", "light": "lit"})
    );
    // No pull request, one that changes nothing, and one herd read only in part.
    let none = pr(&[], &["risk:10"]);
    let mut part = inside.clone();
    part.files_total = 140;
    let mut unread = inside.clone();
    unread.files = None;
    for item in [
        app_item(None),
        app_item(Some(&none)),
        app_item(Some(&part)),
        app_item(Some(&unread)),
    ] {
        let d = run(&p, K::NudgeContinue, Some(item), &docs);
        assert_eq!(lane_layer(&d)["lane"], "app", "{item:?}");
        assert_eq!(d.level, Some(Level::Suggest), "{item:?}");
    }
}

/// A band keeps an item of a switched lane Lit while its pull request is labelled above it,
/// or while herd hasn't read its labels.
#[test]
fn a_band_keeps_an_item_above_it_lit() {
    let p = paths_policy();
    let docs = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let low = pr(&["docs/guide.md"], &["risk:40", "complexity:90"]);
    assert_eq!(
        run(&p, K::NudgeContinue, Some(app_item(Some(&low))), &docs).level,
        Some(Level::Auto)
    );
    for (labels, why) in [
        (
            &["risk:41"][..],
            "example-org/app#12 is labelled risk:41, above the 40 lane docs takes",
        ),
        (
            &["risk:10", "risk:75"][..],
            "example-org/app#12 is labelled risk:75, above the 40 lane docs takes",
        ),
    ] {
        let high = pr(&["docs/guide.md"], labels);
        let item = app_item(Some(&high));
        let d = run(&p, K::NudgeContinue, Some(item), &docs);
        assert_eq!(d.level, Some(Level::Suggest), "{labels:?}");
        assert_eq!(
            lane_layer(&d),
            json!({"layer": "lane", "lane": "docs", "light": "lit", "band": why})
        );
        let st = standing(&p, &item, &docs);
        assert_eq!((st.light(), st.outside.as_deref()), ("lit", Some(why)));
    }
    // Labels not read: the same.
    let mut unread = low.clone();
    unread.labels = None;
    let d = run(&p, K::NudgeContinue, Some(app_item(Some(&unread))), &docs);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        lane_layer(&d)["band"],
        "lane docs takes risk up to 40, and herd has not read the labels of example-org/app#12"
    );
}

/// Only a band herd read past is a drop for good: herdd holds the item for it (source
/// `band`) at that head. A missing or unread label keeps the item Lit only while it stays so,
/// or a pull request that is labelled late would be held by every read before.
#[test]
fn only_a_band_read_past_drops_an_item_for_good() {
    let p = paths_policy();
    let lane = &p.lane[0];
    let over = pr(&["docs/guide.md"], &["risk:75"]);
    assert_eq!(
        lane.over_band(&over, &p.band_labels).as_deref(),
        Some("example-org/app#12 is labelled risk:75, above the 40 lane docs takes")
    );
    let inside = pr(&["docs/guide.md"], &["risk:40"]);
    let missing = pr(&["docs/guide.md"], &["bug"]);
    let mut unread = inside.clone();
    unread.labels = None;
    for p2 in [&inside, &missing, &unread] {
        assert_eq!(lane.over_band(p2, &p.band_labels), None, "{p2:?}");
    }
    assert!(lane
        .outside_band(&app_item(Some(&missing)), &p.band_labels)
        .is_none());
}

/// A pull request with no label of a band's kind changes nothing: the lane's switch reaches
/// the item as it would without `max_risk` or `max_complexity`, while `max_files` and
/// `max_lines` still bound it.
#[test]
fn a_missing_band_label_changes_nothing() {
    let mut p = paths_policy();
    p.lane[0].max_complexity = Some(50);
    let docs = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    for labels in [
        &[][..],
        &["bug"][..],
        &["complexity:20"][..],
        &["risk:10"][..],
    ] {
        let none = pr(&["docs/guide.md"], labels);
        let d = run(&p, K::NudgeContinue, Some(app_item(Some(&none))), &docs);
        assert_eq!(d.level, Some(Level::Auto), "{labels:?}");
        assert_eq!(lane_layer(&d)["lane"], "docs", "{labels:?}");
        assert!(lane_layer(&d).get("band").is_none(), "{labels:?}");
        let st = standing(&p, &app_item(Some(&none)), &docs);
        assert_eq!((st.light(), st.outside.as_deref()), ("dark", None));
    }
    // A label of the other kind above its bound still keeps it Lit.
    let high = pr(&["docs/guide.md"], &["complexity:51"]);
    let d = run(&p, K::NudgeContinue, Some(app_item(Some(&high))), &docs);
    assert_eq!(d.level, Some(Level::Suggest));
    // No label, and more files than max_files: the size keeps it Lit.
    p.lane[0].max_files = Some(1);
    let wide = pr(&["docs/a.md", "docs/b.md"], &[]);
    let d = run(&p, K::NudgeContinue, Some(app_item(Some(&wide))), &docs);
    assert_eq!(d.level, Some(Level::Suggest));
    assert!(
        lane_layer(&d)["band"]
            .as_str()
            .is_some_and(|b| b.contains("changes 2 files")),
        "{d:?}"
    );
}

/// `max_files` and `max_lines` bound the size of a change: past one the item stays Lit for
/// good, as past a label. A size herd hasn't read keeps it Lit until it has.
#[test]
fn a_change_past_its_lanes_size_stays_lit() {
    let mut p = paths_policy();
    p.lane[0].max_risk = None;
    p.lane[0].max_files = Some(2);
    p.lane[0].max_lines = Some(100);
    let docs = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let small = pr(&["docs/a.md", "docs/b.md"], &[]);
    assert_eq!(
        run(&p, K::NudgeContinue, Some(app_item(Some(&small))), &docs).level,
        Some(Level::Auto)
    );
    let mut long = small.clone();
    long.lines = Some(101);
    let wide = pr(&["docs/a.md", "docs/b.md", "docs/c.md"], &[]);
    for (pr, why) in [
        (
            &wide,
            "example-org/app#12 changes 3 files at 9f2c1ab, more than the 2 lane docs takes",
        ),
        (
            &long,
            "example-org/app#12 changes 101 lines at 9f2c1ab, more than the 100 lane docs takes",
        ),
    ] {
        let d = run(&p, K::NudgeContinue, Some(app_item(Some(pr))), &docs);
        assert_eq!(d.level, Some(Level::Suggest), "{why}");
        assert_eq!(lane_layer(&d)["band"], why);
        assert_eq!(
            p.lane[0].over_band(pr, &p.band_labels).as_deref(),
            Some(why)
        );
    }
    let mut unread = small.clone();
    unread.lines = None;
    let d = run(&p, K::NudgeContinue, Some(app_item(Some(&unread))), &docs);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        lane_layer(&d)["band"],
        "lane docs takes up to 100 changed lines, and herd has not read how many lines \
         example-org/app#12 changes"
    );
    assert_eq!(p.lane[0].over_band(&unread, &p.band_labels), None);
}

/// The profile names the label prefixes (`[band_labels]`); `risk:` and `complexity:` are
/// only the defaults.
#[test]
fn a_band_reads_the_labels_the_profile_names() {
    let p = parse_policy(&format!(
        "{PATHS}\n[band_labels]\nrisk = \"size/\"\ncomplexity = \"effort-\"\n"
    ))
    .expect("the prefixes parse");
    assert_eq!(
        (
            p.band_labels.risk.as_str(),
            p.band_labels.complexity.as_str()
        ),
        ("size/", "effort-")
    );
    let docs = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let small = pr(&["docs/guide.md"], &["size/30", "risk:90"]);
    assert_eq!(
        run(&p, K::NudgeContinue, Some(app_item(Some(&small))), &docs).level,
        Some(Level::Auto)
    );
    let big = pr(&["docs/guide.md"], &["size/60", "risk:10"]);
    let d = run(&p, K::NudgeContinue, Some(app_item(Some(&big))), &docs);
    assert_eq!(
        lane_layer(&d)["band"],
        "example-org/app#12 is labelled size/60, above the 40 lane docs takes"
    );
    // Untouched, the defaults read as before.
    assert_eq!(
        (
            paths_policy().band_labels.risk.as_str(),
            paths_policy().band_labels.complexity.as_str()
        ),
        ("risk:", "complexity:")
    );
}

/// A nudge herd approved by itself under the switch, for an item whose label then rose
/// above the band, goes back to waiting before herd acts, and says why.
#[test]
fn a_label_that_rises_above_the_band_sends_back_what_herd_approved() {
    use herd_profile::policy::{at_intent, AtIntent, Stored};
    use herd_protocol::ApprovedBy;
    let p = paths_policy();
    let docs = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let low = pr(&["docs/guide.md"], &["risk:20"]);
    let then = run(&p, K::NudgeContinue, Some(app_item(Some(&low))), &docs);
    assert_eq!(then.level, Some(Level::Auto));
    let high = pr(&["docs/guide.md"], &["risk:80"]);
    let now = run(&p, K::NudgeContinue, Some(app_item(Some(&high))), &docs);
    let stored = Stored {
        approved_by: Some(ApprovedBy::Herd),
        level: then.level,
        trace: Some(&then.trace),
    };
    match at_intent(K::NudgeContinue, &stored, &now) {
        AtIntent::Back { reason, .. } => assert_eq!(
            reason,
            "its level fell from auto to suggest before herd acted: example-org/app#12 is \
             labelled risk:80, above the 40 lane docs takes"
        ),
        other => panic!("{other:?}"),
    }
}

/// A hard stop is herd's hold on the item, so a lane can't reach it, not even one whose
/// paths name the very file: the lane narrows where its switch reaches, the hard stop is
/// a floor under every lane.
#[test]
fn a_hard_stop_hit_holds_the_item_lit_in_any_lane() {
    let mut p = paths_policy();
    p.lane[0].match_.paths = Some(vec![".github/**".into()]);
    let docs = [switch("docs", Light::Dark, &[K::NudgeContinue])];
    let ci = pr(&[".github/workflows/ci.yml"], &["risk:5"]);
    // Before herd read the push: dark.
    assert_eq!(
        run(&p, K::NudgeContinue, Some(app_item(Some(&ci))), &docs).level,
        Some(Level::Auto)
    );
    // What herdd holds the item with when it reads it.
    let why = ci.hard_stop(&p.hard_stops.paths).expect("a hit");
    assert_eq!(
        why,
        "example-org/app#12 changes .github/workflows/ci.yml at 9f2c1ab, a hard stop (.github/**)"
    );
    let holds = [held("hard_stop", "hard_stop", &why)];
    let item = LaneItem {
        holds: &holds,
        ..app_item(Some(&ci))
    };
    let d = run(&p, K::NudgeContinue, Some(item), &docs);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        lane_layer(&d),
        json!({"layer": "lane", "lane": "docs", "light": "lit", "holds": holds})
    );
    // Every glob of the example profile, and the files that pass.
    for f in [
        "AGENTS.md",
        "sub/CLAUDE.md",
        ".claude/settings.json",
        "infra/main.tf",
        "helm/values.yaml",
    ] {
        assert!(
            pr(&[f], &[]).hard_stop(&p.hard_stops.paths).is_some(),
            "{f}"
        );
    }
    for f in [
        "docs/AGENTS.txt",
        "src/.claude.rs",
        "helmfile.yaml",
        "main.tfvars",
    ] {
        assert_eq!(pr(&[f], &[]).hard_stop(&p.hard_stops.paths), None, "{f}");
    }
}

/// A lane may only narrow: a glob herd can't read, a band key it doesn't know, a light that
/// lowers and a table above a kind's ceiling are refused when the file is checked, and every
/// change that would let a switch reach more (a wider path, a higher band or none, a hard
/// stop taken out) waits for the owner.
#[test]
fn a_lane_that_tries_to_widen_is_refused_or_waits() {
    let bad = |from: &str, to: &str| {
        let t = PATHS.replace(from, to);
        assert_ne!(t, PATHS, "{to}");
        errors(&t)
    };
    let e = bad("\"docs/**\", \"*.md\"", "\"/docs/**\"");
    assert!(
        e.iter().any(|(k, _)| k == "lane[0].match.paths[0]"),
        "{e:?}"
    );
    let e = bad("paths = [\"docs/**\", \"*.md\"]", "paths = []");
    assert!(e.iter().any(|(k, _)| k == "lane[0].match.paths"), "{e:?}");
    let e = bad("\"helm/**\"]", "\"helm/\"]");
    assert!(e.iter().any(|(k, _)| k == "hard_stops.paths[5]"), "{e:?}");
    let e = bad("max_risk = 40", "max_risk = -1");
    assert!(!e.is_empty(), "{e:?}");
    let e = bad("max_risk = 40", "min_risk = 40");
    assert!(!e.is_empty(), "{e:?}");
    let e = bad(
        "dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 8\nmax_risk",
        "dark = { \"merge\" = \"auto\" }\nmax_hours = 8\nmax_risk",
    );
    assert!(
        e.iter().any(|(k, _)| k == "lane[0].dark.\"merge\""),
        "{e:?}"
    );
    // What waits for the owner, and what applies at once.
    let class = |from: &str, to: &str| {
        let t = PATHS.replace(from, to);
        assert_ne!(t, PATHS, "{to}");
        classify("policy.toml", Some(PATHS), &t)
    };
    assert_eq!(
        class("\"docs/**\", \"*.md\"", "\"**\""),
        ChangeClass::Guarded
    );
    assert_eq!(
        class("max_risk = 40", "max_risk = 60"),
        ChangeClass::Guarded
    );
    assert_eq!(class("max_risk = 40\n", ""), ChangeClass::Guarded);
    assert_eq!(class(", \"helm/**\"]", "]"), ChangeClass::Guarded);
    assert_eq!(
        class("max_risk = 40", "max_risk = 20"),
        ChangeClass::Tighten
    );
    assert_eq!(
        class("max_risk = 40", "max_risk = 40\nmax_complexity = 10"),
        ChangeClass::Tighten
    );
    assert_eq!(
        class("\"helm/**\"]", "\"helm/**\", \"gitops/**\"]"),
        ChangeClass::Tighten
    );
    // The size bands run the same way; another label prefix always waits.
    assert_eq!(
        class(
            "max_risk = 40",
            "max_risk = 40\nmax_files = 20\nmax_lines = 400"
        ),
        ChangeClass::Tighten
    );
    let sized = PATHS.replace("max_risk = 40", "max_risk = 40\nmax_lines = 400");
    assert_eq!(
        classify(
            "policy.toml",
            Some(&sized),
            &sized.replace("max_lines = 400", "max_lines = 800")
        ),
        ChangeClass::Guarded
    );
    assert_eq!(
        classify(
            "policy.toml",
            Some(&sized),
            &sized.replace("max_lines = 400", "")
        ),
        ChangeClass::Guarded
    );
    assert_eq!(
        classify(
            "policy.toml",
            Some(PATHS),
            &format!("{PATHS}\n[band_labels]\nrisk = \"size/\"\n")
        ),
        ChangeClass::Guarded
    );
    let e = errors(&format!("{PATHS}\n[band_labels]\nrisk = \" \"\n"));
    assert!(e.iter().any(|(k, _)| k == "band_labels.risk"), "{e:?}");
    // The card says each in a sentence.
    let said = |from: &str, to: &str| {
        policy_changes(
            &paths_policy(),
            &parse_policy(&PATHS.replace(from, to)).unwrap(),
        )
    };
    assert_eq!(
        said(", \"helm/**\"]", "]"),
        ["removes the hard stop helm/**"]
    );
    assert_eq!(
        said("max_risk = 40", "max_risk = 60"),
        ["lane docs takes items labelled risk up to 60 instead of 40"]
    );
    assert_eq!(
        said("max_risk = 40", "max_risk = 40\nmax_lines = 400"),
        ["lane docs takes only items whose pull request changes up to 400 lines"]
    );
    assert_eq!(
        policy_changes(
            &paths_policy(),
            &parse_policy(&format!("{PATHS}\n[band_labels]\nrisk = \"size/\"\n")).unwrap(),
        ),
        ["max_risk reads labels that start with \"size/\" instead of \"risk:\""]
    );
    assert_eq!(
        said("\"docs/**\", \"*.md\"", "\"docs/**\""),
        ["changes what lane docs covers from items of repo example-org/app, paths docs/**, *.md \
          to items of repo example-org/app, paths docs/**"]
    );
}

// ------------------------------------------------------------------ presets

/// The two lanes with both presets written.
fn with_presets(presets: &str) -> String {
    format!("{LANES}\n[presets]\n{presets}\n")
}

/// A preset gives every lane a light, in file order: the one it names, Lit for the rest.
/// `today` is every lane Lit, written or not. A preset that is not written is none, so the
/// board and the CLI can't apply a preset the owner never defined. The lights alone, as
/// earlier profiles wrote them, still read, with no length.
#[test]
fn a_preset_gives_every_lane_a_light() {
    use herd_profile::files::PresetLength;
    use herd_protocol::LaneLight as L;
    let p = parse_policy(&with_presets(
        "recommended = { docs = \"dim\" }\nnight = { docs = \"dark\", research = \"dark\" }\n\
         [presets.evening]\nlights = { docs = \"dark\" }\nfor = \"3h\"\n\
         [presets.weekend]\nlights = { research = \"dark\" }\nuntil = \"07:00\"",
    ))
    .expect("the presets are valid");
    assert_eq!(
        p.preset("recommended"),
        Some(vec![("docs", L::Dim), ("research", L::Lit)])
    );
    assert_eq!(
        p.preset("night"),
        Some(vec![("docs", L::Dark), ("research", L::Dark)])
    );
    assert_eq!(
        p.preset("evening"),
        Some(vec![("docs", L::Dark), ("research", L::Lit)])
    );
    assert_eq!(
        p.preset("today"),
        Some(vec![("docs", L::Lit), ("research", L::Lit)])
    );
    let length = |n: &str| p.presets.0[n].length();
    assert_eq!(length("night"), None);
    assert_eq!(length("evening"), Some(PresetLength::For(3 * 3_600_000)));
    assert_eq!(length("weekend"), Some(PresetLength::Until(7 * 60)));
    let bare = lanes();
    assert_eq!(bare.preset("night"), None);
    assert_eq!(
        bare.preset("today"),
        Some(vec![("docs", L::Lit), ("research", L::Lit)])
    );
}

/// A preset names lanes of the file and lights they can take: research has no dim table,
/// so a dim research could never be switched. `today` is herd's own, a name is a lane-like
/// word, and a length is one time or one duration, for a preset that switches something.
#[test]
fn a_bad_preset_is_refused_with_its_key() {
    let e = errors(&with_presets("night = { ops = \"dark\" }"));
    assert!(
        e.iter()
            .any(|(k, m)| k == "presets.night.ops" && m.contains("no lane")),
        "{e:?}"
    );
    let e = errors(&with_presets("recommended = { research = \"dim\" }"));
    assert!(
        e.iter()
            .any(|(k, m)| k == "presets.recommended.research" && m.contains("raises nothing")),
        "{e:?}"
    );
    assert!(!errors(&with_presets("night = { docs = \"off\" }")).is_empty());
    let e = errors(&with_presets("today = { docs = \"lit\" }"));
    assert!(e.iter().any(|(k, _)| k == "presets.today"), "{e:?}");
    let e = errors(&with_presets("Night = { docs = \"dark\" }"));
    assert!(e.iter().any(|(k, _)| k == "presets.Night"), "{e:?}");
    let table = |body: &str| errors(&with_presets(&format!("[presets.late]\n{body}")));
    for (body, says) in [
        (
            "lights = { docs = \"dark\" }\nuntil = \"7am\"",
            "not a time",
        ),
        (
            "lights = { docs = \"dark\" }\nfor = \"forever\"",
            "not a duration",
        ),
        (
            "lights = { docs = \"dark\" }\nuntil = \"07:00\"\nfor = \"8h\"",
            "not both",
        ),
        (
            "lights = { docs = \"lit\" }\nfor = \"8h\"",
            "only turns lanes Lit",
        ),
    ] {
        let e = table(body);
        assert!(
            e.iter()
                .any(|(k, m)| k == "presets.late" && m.contains(says)),
            "{body}: {e:?}"
        );
    }
    assert!(!table("lights = { docs = \"dark\" }\nhours = 8").is_empty());
    assert!(!table("lights = { docs = \"drak\" }").is_empty());
}

/// A preset that does less tightens and applies at once; one that does more waits, so a
/// click on Night does what the owner approved Night to do.
#[test]
fn a_darker_preset_waits_and_a_lighter_one_tightens() {
    let before = with_presets("night = { docs = \"dim\", research = \"dark\" }");
    let class = |to: &str| classify("policy.toml", Some(&before), &with_presets(to));
    assert_eq!(
        class("night = { docs = \"dark\", research = \"dark\" }"),
        ChangeClass::Guarded
    );
    assert_eq!(
        class("night = { docs = \"dim\", research = \"dark\" }\nrecommended = {}"),
        ChangeClass::Guarded
    );
    assert_eq!(class("night = { docs = \"dim\" }"), ChangeClass::Tighten);
    assert_eq!(
        class("night = { docs = \"lit\", research = \"dark\" }"),
        ChangeClass::Tighten
    );
    assert_eq!(
        classify("policy.toml", Some(&before), LANES),
        ChangeClass::Tighten
    );
    assert_eq!(
        classify("policy.toml", Some(LANES), &before),
        ChangeClass::Guarded
    );
    // The same lights written as a table are no change; a length is one that waits, a
    // shorter `for` or none tightens.
    let night = |len: &str| {
        format!("[presets.night]\nlights = {{ docs = \"dim\", research = \"dark\" }}\n{len}")
    };
    assert_eq!(class(&night("")), ChangeClass::Free);
    assert_eq!(class(&night("for = \"8h\"")), ChangeClass::Guarded);
    let long = with_presets(&night("for = \"8h\""));
    let from_long = |to: &str| classify("policy.toml", Some(&long), &with_presets(to));
    assert_eq!(from_long(&night("for = \"4h\"")), ChangeClass::Tighten);
    assert_eq!(from_long(&night("for = \"9h\"")), ChangeClass::Guarded);
    assert_eq!(from_long(&night("until = \"07:00\"")), ChangeClass::Guarded);
    assert_eq!(from_long(&night("")), ChangeClass::Tighten);
    // The card says each in a sentence.
    let a = parse_policy(&before).unwrap();
    let said = |to: &str| policy_changes(&a, &parse_policy(&with_presets(to)).unwrap());
    assert_eq!(
        said("night = { docs = \"dark\", research = \"dark\" }"),
        ["makes the preset night set lane docs dark instead of dim"]
    );
    assert_eq!(
        said(&night("until = \"07:00\"")),
        ["makes the preset night last until 07:00"]
    );
    assert_eq!(
        policy_changes(&lanes(), &a),
        ["adds the preset night: lane docs dim, lane research dark, every other lane lit"]
    );
}

// ------------------------------------------------------------------ schedules

/// The two lanes, with docs opening by itself on weeknights.
fn scheduled(schedule: &str) -> String {
    LANES.replacen(
        "max_hours = 8\n",
        &format!("max_hours = 10\nschedule = {schedule}\n"),
        1,
    )
}

const WEEKNIGHTS: &str = r#"{ days = ["mon", "tue", "wed", "thu", "fri"], from = "22:00", until = "07:00", light = "dark" }"#;

/// A schedule names days, two times, a light its lane can take, an opening that fits in the
/// lane's `max_hours`, and a time zone this machine has.
#[test]
fn a_schedule_is_checked_with_its_key() {
    let p = parse_policy(&scheduled(WEEKNIGHTS)).expect("a valid schedule");
    let s = p.lane[0].schedule.as_ref().unwrap();
    assert_eq!(s.minutes(), Some(9 * 60));
    let (minute, days) = s.opens().unwrap();
    assert_eq!(minute, 22 * 60);
    assert_eq!(days, [true, true, true, true, true, false, false]);
    let bad = |schedule: &str| errors(&scheduled(schedule));
    for (schedule, key, says) in [
        (
            r#"{ days = [], from = "22:00", until = "07:00", light = "dark" }"#,
            "lane[0].schedule.days",
            "at least one day",
        ),
        (
            r#"{ days = ["monday"], from = "22:00", until = "07:00", light = "dark" }"#,
            "lane[0].schedule.days",
            "not a day",
        ),
        (
            r#"{ days = ["mon"], from = "10pm", until = "07:00", light = "dark" }"#,
            "lane[0].schedule.from",
            "not a time",
        ),
        (
            r#"{ days = ["mon"], from = "22:00", until = "22:00", light = "dark" }"#,
            "lane[0].schedule.until",
            "another time",
        ),
        (
            r#"{ days = ["mon"], from = "20:00", until = "07:00", light = "dark" }"#,
            "lane[0].schedule.until",
            "longer than the lane's max_hours",
        ),
        (
            r#"{ days = ["mon"], from = "22:00", until = "07:00", light = "dark", timezone = "../etc" }"#,
            "lane[0].schedule.timezone",
            "not a time zone name",
        ),
    ] {
        let e = bad(schedule);
        assert!(
            e.iter().any(|(k, m)| k == key && m.contains(says)),
            "{schedule}: {e:?}"
        );
    }
    // research has no dim table.
    let e = errors(&LANES.replacen(
        "max_hours = 12\n",
        "max_hours = 12\nschedule = { days = [\"sat\"], from = \"09:00\", until = \"17:00\", light = \"dim\" }\n",
        1,
    ));
    assert!(
        e.iter()
            .any(|(k, m)| k == "lane[1].schedule.light" && m.contains("raises nothing")),
        "{e:?}"
    );
    assert!(
        !bad(r#"{ days = ["mon"], from = "22:00", until = "07:00", light = "lit" }"#).is_empty()
    );
    assert!(!bad(
        r#"{ days = ["mon"], from = "22:00", until = "07:00", light = "dark", at = "x" }"#
    )
    .is_empty());
}

/// Adding a schedule, or one that opens more, waits: each opening raises what the owner
/// approved. Taking one out, fewer days or a lighter light open less and apply at once.
#[test]
fn a_schedule_that_opens_more_waits_and_one_that_opens_less_tightens() {
    let base = scheduled(WEEKNIGHTS);
    let unscheduled = LANES.replacen("max_hours = 8\n", "max_hours = 10\n", 1);
    let class = |to: &str| classify("policy.toml", Some(&base), &scheduled(to));
    assert_eq!(
        classify("policy.toml", Some(&unscheduled), &base),
        ChangeClass::Guarded
    );
    assert_eq!(
        classify("policy.toml", Some(&base), &unscheduled),
        ChangeClass::Tighten
    );
    let tighter = [
        r#"{ days = ["mon", "tue"], from = "22:00", until = "07:00", light = "dark" }"#,
        r#"{ days = ["mon", "tue", "wed", "thu", "fri"], from = "22:00", until = "07:00", light = "dim" }"#,
    ];
    for t in tighter {
        assert_eq!(class(t), ChangeClass::Tighten, "{t}");
    }
    let looser = [
        r#"{ days = ["mon", "tue", "wed", "thu", "fri", "sat"], from = "22:00", until = "07:00", light = "dark" }"#,
        r#"{ days = ["mon", "tue", "wed", "thu", "fri"], from = "23:00", until = "07:00", light = "dark" }"#,
        r#"{ days = ["mon", "tue", "wed", "thu", "fri"], from = "22:00", until = "07:00", light = "dark", timezone = "UTC" }"#,
    ];
    for t in looser {
        assert_eq!(class(t), ChangeClass::Guarded, "{t}");
    }
    let a = parse_policy(&unscheduled).unwrap();
    assert_eq!(
        policy_changes(&a, &parse_policy(&base).unwrap()),
        ["opens lane docs by itself: dark on mon, tue, wed, thu, fri at 22:00 until 07:00"]
    );
    assert_eq!(
        policy_changes(&parse_policy(&base).unwrap(), &a),
        ["stops opening lane docs by itself"]
    );
}
