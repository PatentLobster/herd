//! `[breakers]` in `policy.toml` (profile.md section 3, "`[breakers]`"): its compiled values,
//! what applies at once and what waits, and the card's sentences. A breaker only takes away,
//! so tripping it sooner tightens and later, or never, waits for the owner.

use herd_profile::ack::{classify, ChangeClass};
use herd_profile::diff::policy_changes;
use herd_profile::files::{parse_policy, BreakersCfg};

const BASE: &str = "schema = 0\n";

fn with(table: &str) -> String {
    format!("{BASE}\n[breakers]\n{table}\n")
}

#[test]
fn without_the_table_the_breakers_are_on() {
    let p = parse_policy(BASE).unwrap();
    assert_eq!(
        p.breakers,
        BreakersCfg {
            ci_rounds: 2,
            no_progress: 4,
            fix_rounds: 2,
            foreign_commits: true,
            red_base: true,
            out_of_scope: true,
        }
    );
    // A key left out keeps its compiled value; an unknown key is an error.
    let p = parse_policy(&with("ci_rounds = 3")).unwrap();
    assert_eq!((p.breakers.ci_rounds, p.breakers.no_progress), (3, 4));
    assert!(parse_policy(&with("ci_round = 3")).is_err());
}

#[test]
fn sooner_applies_at_once_and_later_or_never_waits() {
    let class = |from: &str, to: &str| classify("policy.toml", Some(from), to);
    let base = with("ci_rounds = 2\nno_progress = 4");
    assert_eq!(
        class(&base, &with("ci_rounds = 1\nno_progress = 4")),
        ChangeClass::Tighten
    );
    assert_eq!(
        class(&base, &with("ci_rounds = 2\nno_progress = 3")),
        ChangeClass::Tighten
    );
    assert_eq!(
        class(&base, &with("ci_rounds = 3\nno_progress = 4")),
        ChangeClass::Guarded
    );
    // 0 turns a breaker off: the loosest of all.
    assert_eq!(
        class(&base, &with("ci_rounds = 0\nno_progress = 4")),
        ChangeClass::Guarded
    );
    let off = with("ci_rounds = 0\nno_progress = 0");
    assert_eq!(class(&off, &base), ChangeClass::Tighten);
    // Taking the table out is the compiled values: from off, that tightens.
    assert_eq!(class(&off, BASE), ChangeClass::Tighten);
    assert_eq!(class(&base, BASE), ChangeClass::Free);
    assert_eq!(class(&with("ci_rounds = 1"), BASE), ChangeClass::Guarded);
}

#[test]
fn a_breaker_switched_on_or_tripping_sooner_tightens_and_the_opposite_waits() {
    let class = |from: &str, to: &str| classify("policy.toml", Some(from), to);
    // Each switch on its own: turning it off waits, turning it on applies at once.
    for key in ["foreign_commits", "red_base", "out_of_scope"] {
        let on = with(&format!("{key} = true"));
        let off = with(&format!("{key} = false"));
        assert_eq!(class(&on, &off), ChangeClass::Guarded, "{key}");
        assert_eq!(class(&off, &on), ChangeClass::Tighten, "{key}");
        // They are on without the table.
        assert_eq!(class(BASE, &on), ChangeClass::Free, "{key}");
        assert_eq!(class(BASE, &off), ChangeClass::Guarded, "{key}");
    }
    // fix_rounds counts like ci_rounds.
    let base = with("fix_rounds = 2");
    assert_eq!(class(&base, &with("fix_rounds = 1")), ChangeClass::Tighten);
    assert_eq!(class(&base, &with("fix_rounds = 3")), ChangeClass::Guarded);
    assert_eq!(class(&base, &with("fix_rounds = 0")), ChangeClass::Guarded);
    assert_eq!(class(&with("fix_rounds = 0"), &base), ChangeClass::Tighten);
    assert!(parse_policy(&with("red_base = \"yes\"")).is_err());
}

#[test]
fn the_card_says_each_change() {
    let a = parse_policy(&with("ci_rounds = 2\nno_progress = 4")).unwrap();
    let l = parse_policy(&with("ci_rounds = 0\nno_progress = 3")).unwrap();
    assert_eq!(
        policy_changes(&a, &l),
        [
            "changes the breaker on CI rounds one failure gets from 2 to off",
            "changes the breaker on turns herd starts without progress from 4 to 3",
        ]
    );
    let l = parse_policy(&with(
        "fix_rounds = 3\nforeign_commits = false\nout_of_scope = false",
    ))
    .unwrap();
    assert_eq!(
        policy_changes(&parse_policy(BASE).unwrap(), &l),
        [
            "changes the breaker on heads a reviewer asks to fix from 2 to 3",
            "turns the breaker on a commit the worker didn't make off",
            "turns the breaker on files outside the lane's paths off",
        ]
    );
}
