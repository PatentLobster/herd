//! Lane grades (profile.md section 3, "`[grades]`"): the bar, where counts stand against it,
//! what applies at once and what waits, the card's sentences, the audit ceiling of step 4,
//! and a lane in shadow, whose trace records what dark would do and changes nothing.

use herd_profile::ack::{classify, ChangeClass};
use herd_profile::diff::policy_changes;
use herd_profile::files::{
    parse_policy, GradeCounts, GradeStanding, GradesCfg, LaneItem, PolicyToml,
};
use herd_profile::policy::{decide, Caller, DecideInput, DecidedAs, Decision, Subject, SwitchView};
use herd_protocol::{ActorKind, Channel, CommandKind, DoneRule, Level, Light, Role};
use serde_json::Value;

use CommandKind as K;

const BASE: &str = "schema = 0\n";

/// `docs` is in shadow; `app` is not. `pr.merge` is at auto by itself, so the audit is what
/// holds it.
const POLICY: &str = r#"schema = 0

[levels]
"nudge.continue" = "suggest"
"pr.merge" = "auto"

[grades]
runs = 2

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
shadow = true

[[lane]]
name = "app"
match = { repo = "example-org/app" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
"#;

const LANE: &str = "[[lane]]\nname = \"docs\"\nmatch = { repo = \"example-org/docs\" }\n\
                    dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 8\n";

fn policy() -> PolicyToml {
    parse_policy(POLICY).expect("the policy parses and is valid")
}

fn item(repo: &'static str) -> LaneItem<'static> {
    LaneItem {
        plan: "demo",
        repo: Some(repo),
        done_rule: DoneRule::PrMerged,
        holds: &[],
        holds_unread: false,
        pr: None,
    }
}

fn caller(actor: ActorKind, channel: Channel, role: Option<Role>) -> Caller {
    Caller {
        actor,
        channel,
        role,
    }
}

fn herdd() -> Caller {
    caller(ActorKind::Herdd, Channel::Internal, None)
}

fn dark(lane: &str) -> SwitchView {
    SwitchView {
        id: format!("g_{lane}"),
        lane: lane.into(),
        light: Light::Dark,
        kinds: vec![K::NudgeContinue],
        level: Level::Auto,
    }
}

fn run(
    p: &PolicyToml,
    kind: CommandKind,
    who: Caller,
    repo: &'static str,
    switches: &[SwitchView],
    done_in_lane: Option<u32>,
) -> Decision {
    decide(&DecideInput {
        kind,
        caller: who,
        subject: Subject {
            plan: Some("demo"),
            repo: Some(repo),
            item: Some(item(repo)),
            switches,
            done_in_lane,
            ..Subject::default()
        },
        policy: Some(p),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    })
}

fn layers(d: &Decision, layer: &str) -> Vec<Value> {
    d.trace
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| l["layer"] == layer)
        .cloned()
        .collect()
}

fn counts(runs: u32, passed: u32, false_positives: u32, overrides: u32) -> GradeCounts {
    GradeCounts {
        runs,
        passed,
        false_positives,
        overrides,
        reverts: 0,
    }
}

#[test]
fn a_missing_key_is_pulumis_bar_and_no_table_grades_nothing() {
    let p = parse_policy(&format!("{BASE}[grades]\n{LANE}")).unwrap();
    assert_eq!(
        p.grades,
        Some(GradesCfg {
            runs: 20,
            pass: 90,
            false_positives: 5,
            overrides: 10,
            audit: 50,
        })
    );
    assert_eq!(p.grades, Some(GradesCfg::default()));
    let p = parse_policy(&format!("{BASE}{LANE}")).unwrap();
    assert_eq!(p.grades, None);
    assert!(!p.lane[0].shadow);
}

#[test]
fn a_bar_that_can_never_be_met_is_refused() {
    let bad = |body: &str, key: &str| {
        let errs = parse_policy(&format!("{BASE}[grades]\n{body}\n{LANE}"))
            .expect_err(body)
            .into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(errs.contains(key), "{body}: {errs}");
    };
    bad("runs = 0", "grades.runs");
    bad("runs = 31", "grades.runs");
    bad("pass = 100", "grades.pass");
    bad("false_positives = 0", "grades.false_positives");
    bad("false_positives = 101", "grades.false_positives");
    bad("overrides = 0", "grades.overrides");
    bad("overrides = 101", "grades.overrides");
    bad("stars = 5", "stars");
    for ok in [
        "runs = 1",
        "runs = 30",
        "pass = 0",
        "audit = 0",
        "overrides = 100",
    ] {
        parse_policy(&format!("{BASE}[grades]\n{ok}\n{LANE}")).expect(ok);
    }
}

#[test]
fn shadow_needs_a_dark_table() {
    let errs = parse_policy(&format!(
        "{BASE}[[lane]]\nname = \"docs\"\nmatch = {{ repo = \"example-org/docs\" }}\n\
         max_hours = 8\nshadow = true\n"
    ))
    .expect_err("shadow with no dark table");
    assert!(
        errs.iter()
            .any(|e| e.to_string().contains("lane[0].shadow")),
        "{errs:?}"
    );
    assert!(policy().lane[0].shadow);
}

#[test]
fn a_lane_is_graded_from_the_runs_the_bar_asks() {
    let bar = GradesCfg::default();
    assert_eq!(bar.judge(&counts(0, 0, 0, 0)), GradeStanding::Few);
    assert_eq!(bar.judge(&counts(19, 19, 0, 0)), GradeStanding::Few);
    assert_eq!(bar.judge(&counts(20, 19, 0, 0)), GradeStanding::Meets);
    assert_eq!(bar.judge(&counts(30, 30, 1, 2)), GradeStanding::Meets);
}

/// Each comparison is on the counts: "more than 90%" of 20 runs is 19, "fewer than 5%" is 0,
/// "fewer than 10%" is at most 1.
#[test]
fn each_measure_is_held_to_its_line() {
    let bar = GradesCfg::default();
    let below = |c: GradeCounts| match bar.judge(&c) {
        GradeStanding::Below(why) => why,
        other => panic!("{c:?}: {other:?}"),
    };
    assert_eq!(
        below(counts(20, 18, 0, 0)),
        ["independent review passed 18 of 20 runs (90%), not more than the 90% the bar asks"]
    );
    assert_eq!(
        below(counts(20, 19, 1, 0)),
        ["1 of 20 runs were false positives (5%), not fewer than 5%"]
    );
    assert_eq!(bar.judge(&counts(20, 19, 0, 1)), GradeStanding::Meets);
    assert_eq!(
        below(counts(20, 19, 0, 2)),
        ["you overrode 2 of 20 runs (10%), not fewer than 10%"]
    );
    assert_eq!(below(counts(20, 10, 4, 6)).len(), 3);
    assert_eq!(bar.judge(&counts(20, 19, 0, 2)).as_str(), "below");
    assert_eq!(GradeStanding::Few.as_str(), "few");
    assert_eq!(GradeStanding::Meets.as_str(), "meets");
}

#[test]
fn a_new_or_stricter_bar_applies_at_once_and_a_looser_one_waits() {
    let none = format!("{BASE}{LANE}");
    let with = |b: &str| format!("{BASE}[grades]\n{b}\n{LANE}");
    let class = |from: &str, to: &str| classify("policy.toml", Some(from), to);
    let tighten = ChangeClass::Tighten;
    let waits = ChangeClass::Guarded;
    assert_eq!(class(&none, &with("")), tighten);
    assert_eq!(class(&with(""), &with("")), ChangeClass::Unchanged);
    assert_eq!(class(&with(""), &none), waits);
    for (from, to) in [
        ("runs = 20", "runs = 10"),
        ("pass = 90", "pass = 95"),
        ("false_positives = 5", "false_positives = 2"),
        ("overrides = 10", "overrides = 5"),
        ("audit = 50", "audit = 80"),
        ("audit = 0", "audit = 1"),
    ] {
        assert_eq!(class(&with(from), &with(to)), tighten, "{from} to {to}");
        assert_eq!(class(&with(to), &with(from)), waits, "{to} to {from}");
    }
    // One key stricter and another looser waits.
    assert_eq!(
        class(&with("pass = 90\nruns = 20"), &with("pass = 95\nruns = 25")),
        waits
    );
}

#[test]
fn shadow_is_free_to_turn_on_and_off() {
    let plain = format!("{BASE}{LANE}");
    let shadow = format!("{BASE}{LANE}shadow = true\n");
    assert_eq!(
        classify("policy.toml", Some(&plain), &shadow),
        ChangeClass::Free
    );
    assert_eq!(
        classify("policy.toml", Some(&shadow), &plain),
        ChangeClass::Free
    );
    let a = parse_policy(&plain).unwrap();
    let b = parse_policy(&shadow).unwrap();
    assert_eq!(
        policy_changes(&a, &b),
        [
            "runs lane docs in shadow: each command about its items records what dark would do, \
          and nothing more happens"
        ]
    );
    assert_eq!(
        policy_changes(&b, &a),
        ["stops running lane docs in shadow"]
    );
}

#[test]
fn the_card_says_each_change_of_the_bar() {
    let p = |b: &str| parse_policy(&format!("{BASE}{b}\n{LANE}")).unwrap();
    let none = p("");
    let pulumi = p("[grades]");
    let looser = p("[grades]\nruns = 10\npass = 80\naudit = 0");
    assert_eq!(
        policy_changes(&none, &pulumi),
        [
            "grades the lanes: over at least 20 runs, review passes more than 90%, false \
          positives under 5%, overrides under 10%; herd's merges in a lane wait for you until \
          50 of its items are done. A switched lane below the bar is set Lit"
        ]
    );
    assert_eq!(
        policy_changes(&pulumi, &looser),
        [
            "lowers the runs a lane needs before herd grades it from 20 to 10",
            "lowers the share of runs review must pass from 90% to 80%",
            "lowers the done items a lane needs before herd merges there by itself from 50 to 0",
        ]
    );
    assert_eq!(
        policy_changes(&looser, &none),
        [
            "stops grading the lanes (the bar was: over at least 10 runs, review passes more \
          than 80%, false positives under 5%, overrides under 10%; no audit); no lane is set \
          Lit for its grades"
        ]
    );
}

/// Step 4: herd's own `pr.merge` in a lane waits for the owner's click until `audit` of the
/// lane's items are done. It only lowers.
#[test]
fn the_audit_holds_herds_merges_in_a_lane_until_enough_are_done() {
    let p = policy();
    let d = run(&p, K::PrMerge, herdd(), "example-org/docs", &[], Some(49));
    assert_eq!(d.level, Some(Level::Click));
    let caps = layers(&d, "cap");
    assert_eq!(caps.len(), 1, "{}", d.trace);
    assert_eq!(caps[0]["lane"], "docs");
    assert_eq!(caps[0]["done"], 49);
    assert_eq!(caps[0]["audit"], 50);
    assert_eq!(
        caps[0]["why"],
        "audit: 49 of lane docs's items are done, fewer than the 50 [grades] audit asks, so \
         herd's merges there wait for your click"
    );
    // Enough done: the level is what it was.
    let d = run(&p, K::PrMerge, herdd(), "example-org/docs", &[], Some(50));
    assert_eq!(d.level, Some(Level::Auto));
    assert!(layers(&d, "cap").is_empty(), "{}", d.trace);
    // No count (decide_for gives one only for herd's own merge in a lane): no hold.
    let d = run(&p, K::PrMerge, herdd(), "example-org/docs", &[], None);
    assert_eq!(d.level, Some(Level::Auto));
    // An item in no lane is not audited.
    let d = run(&p, K::PrMerge, herdd(), "example-org/other", &[], Some(0));
    assert_eq!(d.level, Some(Level::Auto));
    // audit = 0: none.
    let mut off = p.clone();
    off.grades = Some(GradesCfg {
        audit: 0,
        ..GradesCfg::default()
    });
    let d = run(&off, K::PrMerge, herdd(), "example-org/docs", &[], Some(0));
    assert_eq!(d.level, Some(Level::Auto));
    // Already at click or below: nothing to hold.
    let mut low = p.clone();
    low.levels.insert(K::PrMerge, Level::Suggest);
    let d = run(&low, K::PrMerge, herdd(), "example-org/docs", &[], Some(0));
    assert_eq!(d.level, Some(Level::Suggest));
    assert!(layers(&d, "cap").is_empty());
    // The owner's own request on the board is the click.
    let owner = caller(ActorKind::Owner, Channel::Web, None);
    let d = run(&p, K::PrMerge, owner, "example-org/docs", &[], Some(0));
    assert_eq!(d.as_, DecidedAs::Approved);
}

/// A lane in shadow: the trace records what dark would have given, and the decision is the
/// Lit one.
#[test]
fn shadow_records_what_dark_would_do_and_decides_as_lit() {
    let p = policy();
    let d = run(&p, K::NudgeContinue, herdd(), "example-org/docs", &[], None);
    assert_eq!(d.level, Some(Level::Suggest));
    assert_ne!(d.as_, DecidedAs::Approved);
    let shadow = layers(&d, "shadow");
    assert_eq!(shadow.len(), 1, "{}", d.trace);
    assert_eq!(shadow[0]["lane"], "docs");
    assert_eq!(shadow[0]["light"], "dark");
    assert_eq!(shadow[0]["level"], "auto");
    assert_eq!(shadow[0]["run"], true);
    // The trace before it is the Lit trace, unchanged.
    let mut plain = p.clone();
    plain.lane[0].shadow = false;
    let lit = run(
        &plain,
        K::NudgeContinue,
        herdd(),
        "example-org/docs",
        &[],
        None,
    );
    assert_eq!(lit.level, d.level);
    assert_eq!(lit.as_, d.as_);
    assert!(layers(&lit, "shadow").is_empty());
    let mut without = d.trace.as_array().unwrap().clone();
    without.pop();
    assert_eq!(Value::Array(without), lit.trace);
}

#[test]
fn shadow_is_quiet_when_dark_is_on_or_would_decide_the_same() {
    let p = policy();
    // Dark already: dark decides.
    let d = run(
        &p,
        K::NudgeContinue,
        herdd(),
        "example-org/docs",
        &[dark("docs")],
        None,
    );
    assert_eq!(d.level, Some(Level::Auto));
    assert!(layers(&d, "shadow").is_empty(), "{}", d.trace);
    // Another lane's switch does not count as this one's.
    let d = run(
        &p,
        K::NudgeContinue,
        herdd(),
        "example-org/docs",
        &[dark("app")],
        None,
    );
    assert_eq!(layers(&d, "shadow").len(), 1, "{}", d.trace);
    // A kind dark does not raise.
    let d = run(&p, K::SessionWake, herdd(), "example-org/docs", &[], None);
    assert!(layers(&d, "shadow").is_empty(), "{}", d.trace);
    // A lane not in shadow, and an item in no lane.
    for repo in ["example-org/app", "example-org/other"] {
        let d = run(&p, K::NudgeContinue, herdd(), repo, &[], None);
        assert!(layers(&d, "shadow").is_empty(), "{repo}: {}", d.trace);
    }
    // The owner's own request on the board.
    let owner = caller(ActorKind::Owner, Channel::Web, None);
    let d = run(&p, K::NudgeContinue, owner, "example-org/docs", &[], None);
    assert!(layers(&d, "shadow").is_empty(), "{}", d.trace);
}
