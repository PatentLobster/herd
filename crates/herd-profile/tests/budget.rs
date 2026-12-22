//! The cost ledger's settings: `[prices]` and `[transcripts]` in `profile.toml` (profile.md
//! section 2), and `[budget]` in `policy.toml` (section 3, "`[budget]`"): the tables, the
//! ceiling of step 4 that drops a start of new work in a lane past its budget to `suggest`,
//! what applies at once and what waits, and the card's sentences.

use herd_profile::ack::{classify, ChangeClass};
use herd_profile::diff::policy_changes;
use herd_profile::files::{parse_policy, parse_profile, LaneItem, PolicyToml, PriceCfg, Usd};
use herd_profile::policy::{
    at_intent, decide, Caller, DecideInput, DecidedAs, Decision, Spent, Stored, Subject, SwitchView,
};
use herd_protocol::{ActorKind, ApprovedBy, Channel, CommandKind, DoneRule, Level, Light, Role};
use serde_json::{json, Value};

use CommandKind as K;

const MIN: &str = r#"
schema = 0
name = "example"
[paths]
repos_root = "/home/user/repos"
worktrees_root = "/home/user/worktrees"
[watch]
herdr_session = "default"
"#;

const BASE: &str = "schema = 0\n";

/// Starts at `auto`; docs has a budget of $5 and is switched dark, app has $2 and is Lit,
/// misc has none.
const POLICY: &str = r#"schema = 0

[levels]
"session.start" = "auto"
"dispatch.next" = "auto"

[dispatch]
max_workers = 4

[budget]
lanes = { docs = 5.0, app = 2 }

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto" }
max_hours = 8

[[lane]]
name = "app"
match = { repo = "example-org/app" }
dark = { "nudge.continue" = "auto" }
max_hours = 8

[[lane]]
name = "misc"
match = { repo = "example-org/misc" }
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

fn switches() -> Vec<SwitchView> {
    vec![SwitchView {
        id: "g_docs".into(),
        lane: "docs".into(),
        light: Light::Dark,
        kinds: vec![K::NudgeContinue],
        level: Level::Auto,
    }]
}

fn caller(actor: ActorKind, channel: Channel, role: Option<Role>) -> Caller {
    Caller {
        actor,
        channel,
        role,
    }
}

fn planner() -> Caller {
    caller(ActorKind::Session, Channel::Socket, Some(Role::Planner))
}

fn herdd() -> Caller {
    caller(ActorKind::Herdd, Channel::Internal, None)
}

fn start(
    p: &PolicyToml,
    kind: CommandKind,
    who: Caller,
    repo: &'static str,
    spent: Option<Spent<'_>>,
) -> Decision {
    let switches = switches();
    decide(&DecideInput {
        kind,
        caller: who,
        subject: Subject {
            plan: Some("demo"),
            repo: Some(repo),
            item: Some(item(repo)),
            switches: &switches,
            spent,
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

const DOLLAR: u64 = 1_000_000;

#[test]
fn prices_take_four_numbers_per_model_and_cost_by_the_million() {
    let p = parse_profile(&format!(
        "{MIN}[prices]\n\"example-large\" = {{ input = 5, output = 25.0, cache_read = 0.5, \
         cache_write = 6.25 }}\n"
    ))
    .unwrap();
    let price = p.prices["example-large"];
    assert_eq!(
        price,
        PriceCfg {
            input: Usd(5 * DOLLAR),
            output: Usd(25 * DOLLAR),
            cache_read: Usd(DOLLAR / 2),
            cache_write: Usd(6_250_000),
        }
    );
    // A million of each: 5 + 25 + 0.5 + 6.25 dollars.
    assert_eq!(
        price.micros(1_000_000, 1_000_000, 1_000_000, 1_000_000),
        36_750_000
    );
    // 30 input and 1,200 output tokens: $0.00015 + $0.03, to the nearest millionth.
    assert_eq!(price.micros(30, 1200, 0, 0), 30_150);
    // A price the owner forgot is an error, not a free kind of token; so is a negative one.
    assert!(parse_profile(&format!(
        "{MIN}[prices]\nm = {{ input = 5, output = 25, cache_read = 0.5 }}\n"
    ))
    .is_err());
    assert!(parse_profile(&format!(
        "{MIN}[prices]\nm = {{ input = -5, output = 25, cache_read = 0.5, cache_write = 1 }}\n"
    ))
    .is_err());
    assert!(parse_profile(&format!(
        "{MIN}[prices]\nm = {{ input = 5, output = 25, cache_read = 0.5, cache_write = 1, \
         cache = 2 }}\n"
    ))
    .is_err());
    // herd ships no prices.
    assert!(parse_profile(MIN).unwrap().prices.is_empty());
}

#[test]
fn transcript_folders_are_absolute_or_empty() {
    let p = parse_profile(MIN).unwrap();
    assert_eq!(
        (
            p.transcripts.claude.as_str(),
            p.transcripts.codex.as_str(),
            p.transcripts.pi.as_str()
        ),
        ("", "", "")
    );
    let p = parse_profile(&format!(
        "{MIN}[transcripts]\nclaude = \"/home/user/.claude/projects\"\n"
    ))
    .unwrap();
    assert_eq!(
        p.transcripts.folder("claude"),
        Some("/home/user/.claude/projects")
    );
    assert_eq!(p.transcripts.folder("codex"), Some(""));
    assert_eq!(p.transcripts.folder("cursor"), None);
    assert!(parse_profile(&format!("{MIN}[transcripts]\nclaude = \"projects\"\n")).is_err());
    assert!(parse_profile(&format!("{MIN}[transcripts]\ncursor = \"/x\"\n")).is_err());
}

#[test]
fn prices_and_folders_are_guarded() {
    let class = |to: &str| classify("profile.toml", Some(MIN), to);
    assert_eq!(
        class(&format!(
            "{MIN}[prices]\nm = {{ input = 1, output = 1, cache_read = 1, cache_write = 1 }}\n"
        )),
        ChangeClass::Guarded
    );
    assert_eq!(
        class(&format!(
            "{MIN}[transcripts]\npi = \"/home/user/.pi/agent/sessions\"\n"
        )),
        ChangeClass::Guarded
    );
}

#[test]
fn the_budget_names_lanes_of_the_file_and_warns_at_80_percent_by_default() {
    let p = policy();
    let b = p.budget.as_ref().unwrap();
    assert_eq!(b.warn_percent, 80);
    assert_eq!(b.lane("docs"), Some(Usd(5 * DOLLAR)));
    assert_eq!(b.lane("misc"), None);
    assert_eq!(b.warn_at(Usd(5 * DOLLAR)), Usd(4 * DOLLAR));
    let lanes = "[[lane]]\nname = \"docs\"\nmatch = { repo = \"example-org/docs\" }\n\
                 dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 8\n";
    let with = |budget: &str| parse_policy(&format!("{BASE}[budget]\n{budget}\n{lanes}"));
    assert!(with("lanes = { docs = 1 }").is_ok());
    assert!(with("warn_percent = 50\nlanes = { docs = 1 }").is_ok());
    let e = with("lanes = { dcos = 1 }").unwrap_err();
    assert_eq!(e[0].key.as_deref(), Some("budget.lanes.dcos"));
    assert_eq!(e[0].suggestion.as_deref(), Some("docs"));
    assert!(with("lanes = { docs = 0 }").is_err());
    assert!(with("lanes = { docs = 20000 }").is_err());
    assert!(with("warn_percent = 0\nlanes = { docs = 1 }").is_err());
    assert!(with("warn_percent = 101\nlanes = { docs = 1 }").is_err());
    assert!(with("lanes = { docs = \"5\" }").is_err());
    assert!(with("lane = { docs = 1 }").is_err());
    assert_eq!(parse_policy(BASE).unwrap().budget, None);
}

#[test]
fn under_the_budget_nothing_changes() {
    let p = policy();
    for (kind, who) in [(K::SessionStart, planner()), (K::DispatchNext, herdd())] {
        let d = start(
            &p,
            kind,
            who,
            "example-org/docs",
            Some(Spent::Usd(4_999_999)),
        );
        assert_eq!(d.level, Some(Level::Auto), "{kind}: {}", d.trace);
        assert!(caps(&d).is_empty(), "{}", d.trace);
    }
}

#[test]
fn at_the_budget_a_start_drops_to_suggest_in_any_light() {
    let p = policy();
    for (kind, who) in [(K::SessionStart, planner()), (K::DispatchNext, herdd())] {
        // docs is dark, app is Lit: a budget holds both.
        for (repo, lane, budget, spent) in [
            ("example-org/docs", "docs", 5.0, 5 * DOLLAR),
            ("example-org/app", "app", 2.0, 2_100_000),
        ] {
            let d = start(&p, kind, who, repo, Some(Spent::Usd(spent)));
            assert_eq!(d.level, Some(Level::Suggest), "{kind}: {}", d.trace);
            assert_eq!(d.as_, DecidedAs::Suggested);
            let spent_text = format!("${:.2}", spent as f64 / 1e6);
            assert_eq!(
                caps(&d),
                [json!({"layer": "cap", "level": "suggest", "lane": lane,
                        "budget_usd": budget, "spent_usd": spent as f64 / 1e6,
                        "why": format!("budget: lane {lane} spent {spent_text} today, at least \
                                        its ${budget:.2} [budget], so a start there waits for \
                                        you until midnight")})]
            );
        }
        // A lane with no budget, and an item in no lane, are not held.
        let d = start(
            &p,
            kind,
            who,
            "example-org/misc",
            Some(Spent::Usd(99 * DOLLAR)),
        );
        assert_eq!(d.level, Some(Level::Auto));
        let d = start(
            &p,
            kind,
            who,
            "example-org/other",
            Some(Spent::Usd(99 * DOLLAR)),
        );
        assert_eq!(d.level, Some(Level::Auto));
    }
}

#[test]
fn a_spend_herd_could_not_read_holds_the_start() {
    let d = start(
        &policy(),
        K::DispatchNext,
        herdd(),
        "example-org/docs",
        Some(Spent::Unread("herd has not counted this lane's spend yet")),
    );
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        caps(&d)[0]["why"],
        "budget: herd has not counted this lane's spend yet, so a start in lane docs waits for \
         you"
    );
    assert_eq!(caps(&d)[0]["spent_usd"], Value::Null);
}

#[test]
fn it_only_lowers_and_only_starts_of_new_work() {
    let p = policy();
    let over = Some(Spent::Usd(9 * DOLLAR));
    // The owner's own request on the board is the click: not held.
    let owner = caller(ActorKind::Owner, Channel::Web, None);
    let d = start(&p, K::DispatchNext, owner, "example-org/docs", over);
    assert_eq!(d.as_, DecidedAs::Approved);
    assert!(caps(&d).is_empty(), "{}", d.trace);
    // No spend given (not a start of new work, as decide_for leaves it): nothing is held.
    let d = start(&p, K::SessionStart, planner(), "example-org/docs", None);
    assert_eq!(d.level, Some(Level::Auto));
    // Other kinds are not starts: a running session's nudge goes on.
    let mut nudge = p.clone();
    nudge.levels.insert(K::NudgeContinue, Level::Auto);
    let d = start(&nudge, K::NudgeContinue, herdd(), "example-org/docs", over);
    assert_eq!(d.level, Some(Level::Auto));
    // A level below suggest stays where it is.
    let mut low = p.clone();
    low.levels.insert(K::SessionStart, Level::Observe);
    let d = start(&low, K::SessionStart, planner(), "example-org/docs", over);
    assert_eq!(d.level, Some(Level::Observe));
    assert!(caps(&d).is_empty());
    // Without the table nothing is held.
    let mut none = p.clone();
    none.budget = None;
    let d = start(&none, K::SessionStart, planner(), "example-org/docs", over);
    assert_eq!(d.level, Some(Level::Auto));
}

/// A start herd approved by itself at `auto` that the budget meets right before herd acts
/// goes back to waiting, and its card says why.
#[test]
fn a_start_herd_queued_goes_back_with_the_reason() {
    let p = policy();
    let then = start(
        &p,
        K::DispatchNext,
        herdd(),
        "example-org/docs",
        Some(Spent::Usd(DOLLAR)),
    );
    assert_eq!(then.level, Some(Level::Auto));
    let now = start(
        &p,
        K::DispatchNext,
        herdd(),
        "example-org/docs",
        Some(Spent::Usd(6 * DOLLAR)),
    );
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
                "its level fell from auto to suggest before herd acted: budget: lane docs spent \
                 $6.00 today, at least its $5.00 [budget], so a start there waits for you until \
                 midnight"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_new_or_lower_budget_applies_at_once_and_a_higher_one_or_none_waits() {
    let lanes = "[[lane]]\nname = \"docs\"\nmatch = { repo = \"example-org/docs\" }\n\
                 dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 8\n";
    let none = format!("{BASE}{lanes}");
    let with = |b: &str| format!("{BASE}[budget]\n{b}\n{lanes}");
    let class = |from: &str, to: &str| classify("policy.toml", Some(from), to);
    assert_eq!(
        class(&none, &with("lanes = { docs = 5 }")),
        ChangeClass::Tighten
    );
    assert_eq!(
        class(&with("lanes = { docs = 5 }"), &with("lanes = { docs = 3 }")),
        ChangeClass::Tighten
    );
    assert_eq!(
        class(
            &with("lanes = { docs = 5 }"),
            &with("warn_percent = 50\nlanes = { docs = 5 }")
        ),
        ChangeClass::Tighten
    );
    assert_eq!(
        class(&with("lanes = { docs = 5 }"), &with("lanes = { docs = 5 }")),
        ChangeClass::Unchanged
    );
    assert_eq!(
        class(&with("lanes = { docs = 3 }"), &with("lanes = { docs = 5 }")),
        ChangeClass::Guarded
    );
    assert_eq!(
        class(
            &with("warn_percent = 50\nlanes = { docs = 5 }"),
            &with("lanes = { docs = 5 }")
        ),
        ChangeClass::Guarded
    );
    assert_eq!(
        class(&with("lanes = { docs = 5 }"), &with("")),
        ChangeClass::Guarded
    );
    assert_eq!(
        class(&with("lanes = { docs = 5 }"), &none),
        ChangeClass::Guarded
    );
}

#[test]
fn the_card_says_each_change() {
    let lanes = "[[lane]]\nname = \"docs\"\nmatch = { repo = \"example-org/docs\" }\n\
                 dark = { \"nudge.continue\" = \"auto\" }\nmax_hours = 8\n";
    let p = |b: &str| parse_policy(&format!("{BASE}{b}\n{lanes}")).unwrap();
    let none = p("");
    let five = p("[budget]\nlanes = { docs = 5 }");
    let seven = p("[budget]\nwarn_percent = 90\nlanes = { docs = 7.5 }");
    assert_eq!(
        policy_changes(&none, &five),
        [
            "adds a budget of $5.00 a day to lane docs: past it, starts there wait for you",
            "warns at 80% of a daily budget"
        ]
    );
    assert_eq!(
        policy_changes(&five, &seven),
        [
            "raises lane docs's budget from $5.00 to $7.50 a day",
            "warns at 90% of a daily budget instead of 80%"
        ]
    );
    assert_eq!(
        policy_changes(&five, &none),
        ["removes lane docs's budget of $5.00 a day"]
    );
}

#[test]
fn an_amount_under_a_cent_shows_its_digits() {
    assert_eq!(Usd(0).to_string(), "$0.00");
    assert_eq!(Usd(5 * DOLLAR).to_string(), "$5.00");
    assert_eq!(Usd(4_200).to_string(), "$0.0042");
    assert_eq!(Usd(12_345_678).to_string(), "$12.35");
}

/// [`start`] with the day's total spent so far instead of a lane's.
fn start_total(
    p: &PolicyToml,
    kind: CommandKind,
    who: Caller,
    repo: &'static str,
    spent_total: Option<Spent<'_>>,
) -> Decision {
    let switches = switches();
    decide(&DecideInput {
        kind,
        caller: who,
        subject: Subject {
            plan: Some("demo"),
            repo: Some(repo),
            item: Some(item(repo)),
            switches: &switches,
            spent_total,
            ..Subject::default()
        },
        policy: Some(p),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    })
}

/// [`POLICY`] with a total of $10 a day and $3 per item.
fn with_total() -> PolicyToml {
    parse_policy(&POLICY.replace(
        "lanes = { docs = 5.0, app = 2 }",
        "lanes = { docs = 5.0, app = 2 }\ntotal = 10\nitem = 3",
    ))
    .unwrap()
}

#[test]
fn the_total_and_the_item_budget_are_amounts_above_nothing() {
    let p = with_total();
    let b = p.budget.as_ref().unwrap();
    assert_eq!(
        (b.total, b.item),
        (Some(Usd(10 * DOLLAR)), Some(Usd(3 * DOLLAR)))
    );
    let with = |budget: &str| parse_policy(&format!("{BASE}[budget]\n{budget}\n"));
    assert!(with("total = 0.5").is_ok());
    assert!(with("item = 2").is_ok());
    for (bad, key) in [
        ("total = 0", "budget.total"),
        ("total = 20000", "budget.total"),
        ("item = 0", "budget.item"),
        ("item = 10001", "budget.item"),
    ] {
        let e = with(bad).unwrap_err();
        assert_eq!(e[0].key.as_deref(), Some(key), "{bad}");
    }
    assert!(with("total = \"5\"").is_err());
    assert!(with("totals = 5").is_err());
    assert_eq!(parse_policy(BASE).unwrap().budget, None);
}

#[test]
fn past_the_total_a_start_drops_to_suggest_in_a_lane_or_not() {
    let p = with_total();
    for (kind, who) in [(K::SessionStart, planner()), (K::DispatchNext, herdd())] {
        // docs is dark, misc has no budget of its own, other is in no lane: the total holds
        // all three.
        for repo in ["example-org/docs", "example-org/misc", "example-org/other"] {
            let d = start_total(&p, kind, who, repo, Some(Spent::Usd(10 * DOLLAR)));
            assert_eq!(d.level, Some(Level::Suggest), "{kind} {repo}: {}", d.trace);
            assert_eq!(
                caps(&d),
                [
                    json!({"layer": "cap", "level": "suggest", "total": true, "budget_usd": 10.0,
                        "spent_usd": 10.0,
                        "why": "budget: herd counted $10.00 today, at least the $10.00 total \
                                [budget], so a start waits for you until midnight"})
                ]
            );
            // Under it, nothing changes.
            let d = start_total(&p, kind, who, repo, Some(Spent::Usd(10 * DOLLAR - 1)));
            assert_eq!(d.level, Some(Level::Auto), "{}", d.trace);
            assert!(caps(&d).is_empty(), "{}", d.trace);
        }
    }
    // A total herd could not read holds the start (fail closed).
    let d = start_total(
        &p,
        K::DispatchNext,
        herdd(),
        "example-org/other",
        Some(Spent::Unread("herd has not counted today's spend yet")),
    );
    assert_eq!(d.level, Some(Level::Suggest));
    assert_eq!(
        caps(&d)[0]["why"],
        "budget: herd has not counted today's spend yet, so a start waits for you"
    );
}

#[test]
fn the_total_only_lowers_and_only_starts_of_new_work() {
    let p = with_total();
    let over = Some(Spent::Usd(99 * DOLLAR));
    // The owner's own request on the board is the click.
    let owner = caller(ActorKind::Owner, Channel::Web, None);
    let d = start_total(&p, K::DispatchNext, owner, "example-org/other", over);
    assert_eq!(d.as_, DecidedAs::Approved);
    assert!(caps(&d).is_empty(), "{}", d.trace);
    // A running session's nudge goes on.
    let mut nudge = p.clone();
    nudge.levels.insert(K::NudgeContinue, Level::Auto);
    let d = start_total(&nudge, K::NudgeContinue, herdd(), "example-org/other", over);
    assert_eq!(d.level, Some(Level::Auto));
    // Without a total nothing is held, whatever the spend says.
    let d = start_total(
        &policy(),
        K::SessionStart,
        planner(),
        "example-org/other",
        over,
    );
    assert_eq!(d.level, Some(Level::Auto));
}

#[test]
fn a_new_or_lower_total_or_item_budget_applies_at_once_and_a_higher_one_or_none_waits() {
    let with = |b: &str| format!("{BASE}[budget]\n{b}\n");
    let class = |from: &str, to: &str| classify("policy.toml", Some(from), to);
    for key in ["total", "item"] {
        let five = with(&format!("{key} = 5"));
        let three = with(&format!("{key} = 3"));
        assert_eq!(class(BASE, &five), ChangeClass::Tighten, "{key}");
        assert_eq!(class(&with(""), &five), ChangeClass::Tighten, "{key}");
        assert_eq!(class(&five, &three), ChangeClass::Tighten, "{key}");
        assert_eq!(class(&three, &five), ChangeClass::Guarded, "{key}");
        assert_eq!(class(&five, &with("")), ChangeClass::Guarded, "{key}");
        assert_eq!(class(&five, BASE), ChangeClass::Guarded, "{key}");
        assert_eq!(class(&five, &five), ChangeClass::Unchanged, "{key}");
    }
}

#[test]
fn the_card_says_each_change_of_the_total_and_the_item_budget() {
    let p = |b: &str| parse_policy(&format!("{BASE}{b}\n")).unwrap();
    let none = p("");
    let some = p("[budget]\ntotal = 20\nitem = 4");
    let more = p("[budget]\ntotal = 25\nitem = 2.5");
    assert_eq!(
        policy_changes(&none, &some),
        [
            "adds a total budget of $20.00 a day for everything herd counts: past it, starts \
             wait for you",
            "adds a budget of $4.00 per item: herd holds an item each time it spends that much \
             more",
            "warns at 80% of a daily budget"
        ]
    );
    assert_eq!(
        policy_changes(&some, &more),
        [
            "raises the total budget from $20.00 to $25.00 a day",
            "lowers the budget per item from $4.00 to $2.50"
        ]
    );
    assert_eq!(
        policy_changes(&some, &none),
        [
            "removes the total budget of $20.00 a day",
            "removes the budget of $4.00 per item"
        ]
    );
}
