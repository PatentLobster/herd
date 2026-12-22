//! `decide()` as one table (profile.md section 3, steps 1 to 7, and the rows it names).

use std::collections::BTreeMap;

use herd_profile::files::{parse_policy, CapCfg, DispatchCfg, PolicyToml};
use herd_profile::policy::{
    compiled_default, compiled_default_in, compiled_max, decide, Caller, DecideInput, DecidedAs,
    GrantView, LevelSet, Subject, CLICK_DEFAULT_KINDS, LEVEL_SET,
};
use herd_protocol::{ActorKind, Channel, CommandClass, CommandKind, GuardMode, Level, Role};

use CommandKind as K;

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

fn owner_socket() -> Caller {
    Caller {
        actor: ActorKind::Owner,
        channel: Channel::Socket,
        role: None,
    }
}

fn policy(levels: &[(CommandKind, Level)]) -> PolicyToml {
    PolicyToml {
        levels: levels.iter().copied().collect(),
        ..PolicyToml::default()
    }
}

/// `p` with a `[dispatch]` table that sets `max_workers`: only then does herd start an item
/// by itself.
fn dispatching(mut p: PolicyToml, max_workers: u32) -> PolicyToml {
    p.dispatch = Some(DispatchCfg {
        max_workers,
        max_workers_per_plan: 0,
    });
    p
}

fn grant(kinds: &[CommandKind], level: Level) -> GrantView {
    GrantView {
        kinds: kinds.to_vec(),
        level,
        plan: None,
        repo: None,
    }
}

struct Row {
    name: &'static str,
    kind: CommandKind,
    caller: Caller,
    subject: Subject<'static>,
    policy: Option<PolicyToml>,
    public_auto: bool,
    grants: Vec<GrantView>,
    paused: bool,
    cap_used: Option<u32>,
    want_as: DecidedAs,
    want_level: Option<Level>,
    want_reason: Option<&'static str>,
}

fn row(name: &'static str, kind: CommandKind, caller: Caller) -> Row {
    Row {
        name,
        kind,
        caller,
        subject: Subject::default(),
        policy: None,
        public_auto: false,
        grants: Vec::new(),
        paused: false,
        cap_used: None,
        want_as: DecidedAs::Suggested,
        want_level: None,
        want_reason: None,
    }
}

impl Row {
    fn policy(mut self, p: PolicyToml) -> Self {
        self.policy = Some(p);
        self
    }
    fn subject(mut self, s: Subject<'static>) -> Self {
        self.subject = s;
        self
    }
    fn grants(mut self, g: Vec<GrantView>) -> Self {
        self.grants = g;
        self
    }
    fn paused(mut self) -> Self {
        self.paused = true;
        self
    }
    fn cap_used(mut self, n: u32) -> Self {
        self.cap_used = Some(n);
        self
    }
    fn public_auto(mut self) -> Self {
        self.public_auto = true;
        self
    }
    fn want(mut self, as_: DecidedAs, level: Option<Level>, reason: Option<&'static str>) -> Self {
        self.want_as = as_;
        self.want_level = level;
        self.want_reason = reason;
        self
    }
}

/// A held session; `typing`: the act types into it.
fn held(typing: bool) -> Subject<'static> {
    Subject {
        guard: Some(GuardMode::Held),
        typing,
        ..Subject::default()
    }
}

/// A session herd holds itself until its restart (herdr restored it outside herd's flags);
/// `typing`: the act types into it.
fn restart_hold(typing: bool) -> Subject<'static> {
    Subject {
        restart_hold: true,
        ..held(typing)
    }
}

fn public_repo() -> Subject<'static> {
    Subject {
        repo: Some("example-org/app"),
        repo_public: Some(true),
        ..Subject::default()
    }
}

fn rows() -> Vec<Row> {
    use DecidedAs::*;
    use Level::*;
    let acked = PolicyToml::default;
    vec![
        // Step 1: unacknowledged defaults.
        row("unacked session.start is click", K::SessionStart, planner()).want(
            Suggested,
            Some(Click),
            None,
        ),
        row("unacked session.close is click", K::SessionClose, planner()).want(
            Suggested,
            Some(Click),
            None,
        ),
        row(
            "unacked pr_session.start is click",
            K::PrSessionStart,
            planner(),
        )
        .want(Suggested, Some(Click), None),
        row("unacked session.wake is click", K::SessionWake, herdd()).want(
            Suggested,
            Some(Click),
            None,
        ),
        row("unacked other act kinds suggest", K::NudgeCi, herdd()).want(
            Suggested,
            Some(Suggest),
            None,
        ),
        row("unacked dispatch.next suggest", K::DispatchNext, herdd()).want(
            Suggested,
            Some(Suggest),
            None,
        ),
        row("unacked merge off", K::Merge, herdd()).want(
            Refused("level_off"),
            Some(Off),
            Some("level_off"),
        ),
        // Step 2: the file's level.
        row("file auto runs", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Auto)]))
            .want(Approved, Some(Auto), None),
        row("file observe is observed", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Observe)]))
            .want(Observed, Some(Observe), None),
        row("file off refuses", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Off)]))
            .want(Refused("level_off"), Some(Off), Some("level_off")),
        row(
            "file missing line = compiled default",
            K::SessionStart,
            planner(),
        )
        .policy(acked())
        .want(Suggested, Some(Click), None),
        // Step 3: grants.
        row(
            "grant raises suggest to auto with acked profile",
            K::NudgeCi,
            herdd(),
        )
        .policy(acked())
        .grants(vec![grant(&[K::NudgeCi], Auto)])
        .want(Approved, Some(Auto), None),
        row("grant ignored without acked profile", K::NudgeCi, herdd())
            .grants(vec![grant(&[K::NudgeCi], Auto)])
            .want(Suggested, Some(Suggest), None),
        row("file observe beats a grant", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Observe)]))
            .grants(vec![grant(&[K::NudgeCi], Auto)])
            .want(Observed, Some(Observe), None),
        row("file off beats a grant", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Off)]))
            .grants(vec![grant(&[K::NudgeCi], Auto)])
            .want(Refused("level_off"), Some(Off), Some("level_off")),
        row("grant for another kind does nothing", K::NudgeCi, herdd())
            .policy(acked())
            .grants(vec![grant(&[K::NudgeConflict], Auto)])
            .want(Suggested, Some(Suggest), None),
        row("grant for another plan does nothing", K::NudgeCi, herdd())
            .policy(acked())
            .subject(Subject {
                plan: Some("demo"),
                ..Subject::default()
            })
            .grants(vec![GrantView {
                plan: Some("other".into()),
                ..grant(&[K::NudgeCi], Auto)
            }])
            .want(Suggested, Some(Suggest), None),
        row("grant never lowers", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Auto)]))
            .grants(vec![grant(&[K::NudgeCi], Click)])
            .want(Approved, Some(Auto), None),
        // An away window (a grant) never lifts a cap, pause, or the `click` cap on a rule's start.
        row("an away grant still meets the cap", K::SessionWake, herdd())
            .policy(PolicyToml::default())
            .grants(vec![grant(&[K::SessionWake], Auto)])
            .cap_used(2)
            .want(Refused("cap"), Some(Auto), Some("cap")),
        row("an away grant under the cap runs", K::SessionWake, herdd())
            .policy(PolicyToml::default())
            .grants(vec![grant(&[K::SessionWake], Auto)])
            .cap_used(1)
            .want(Approved, Some(Auto), None),
        row("an away grant waits while paused", K::NudgeCi, herdd())
            .policy(policy(&[]))
            .grants(vec![grant(&[K::NudgeCi], Auto)])
            .paused()
            .want(Suggested, Some(Auto), Some("paused")),
        row(
            "a grant does not lift a rule's start above click",
            K::SessionStart,
            Caller {
                actor: ActorKind::Rule,
                channel: Channel::Rule,
                role: None,
            },
        )
        .policy(policy(&[(K::SessionStart, Auto)]))
        .grants(vec![grant(&[K::SessionStart], Auto)])
        .want(Suggested, Some(Click), None),
        // Step 4: compiled maximum, public cap, composer.
        row("merge clamped to its max click", K::Merge, herdd())
            .policy(policy(&[(K::Merge, Auto)]))
            .want(Suggested, Some(Click), None),
        row(
            "public repository caps comment nudges at click",
            K::NudgeComments,
            herdd(),
        )
        .policy(policy(&[(K::NudgeComments, Auto)]))
        .subject(public_repo())
        .want(Suggested, Some(Click), None),
        row(
            "unknown visibility caps too (fail closed)",
            K::NudgeComments,
            herdd(),
        )
        .policy(policy(&[(K::NudgeComments, Auto)]))
        .subject(Subject {
            repo: Some("example-org/app"),
            ..Subject::default()
        })
        .want(Suggested, Some(Click), None),
        row(
            "private repository is not capped",
            K::NudgeComments,
            herdd(),
        )
        .policy(policy(&[(K::NudgeComments, Auto)]))
        .subject(Subject {
            repo: Some("example-org/app"),
            repo_public: Some(false),
            ..Subject::default()
        })
        .want(Approved, Some(Auto), None),
        row(
            "public_auto lifts the public cap",
            K::NudgeComments,
            herdd(),
        )
        .policy(policy(&[(K::NudgeComments, Auto)]))
        .subject(public_repo())
        .public_auto()
        .want(Approved, Some(Auto), None),
        row(
            "typing without composer is refused",
            K::SessionWake,
            herdd(),
        )
        .policy(policy(&[(K::SessionWake, Auto)]))
        .subject(Subject {
            typing_without_composer: true,
            ..Subject::default()
        })
        .want(Refused("no_composer"), Some(Auto), Some("no_composer")),
        row(
            "no_composer refuses the owner on web too",
            K::SessionStart,
            owner_web(),
        )
        .subject(Subject {
            typing_without_composer: true,
            ..Subject::default()
        })
        .want(Refused("no_composer"), Some(Click), Some("no_composer")),
        // Before step 1: a session the owner took over is held; a guarded one asks first.
        row(
            "a held session parks herdd's nudge",
            K::NudgeContinue,
            herdd(),
        )
        .policy(policy(&[(K::NudgeContinue, Auto)]))
        .subject(held(true))
        .want(Refused("held"), Some(Auto), Some("held")),
        row(
            "a held session refuses the owner's typing too",
            K::PaneReply,
            owner_web(),
        )
        .subject(held(true))
        .want(Refused("held"), None, Some("held")),
        row(
            "the owner on the web may close a held session by force",
            K::SessionClose,
            owner_web(),
        )
        .subject(held(false))
        .want(Approved, Some(Click), None),
        row(
            "a held session refuses a planner's close",
            K::SessionClose,
            planner(),
        )
        .subject(held(false))
        .want(Refused("held"), Some(Click), Some("held")),
        // A session herd holds itself, because herdr restored it outside herd's flags: only
        // the restart that types nothing passes, at the level it has.
        row(
            "herd's own hold lets its restart through at its level",
            K::SessionRestart,
            herdd(),
        )
        .policy(policy(&[(K::SessionRestart, Auto)]))
        .subject(restart_hold(false))
        .want(Approved, Some(Auto), None),
        row(
            "herd's own hold still parks a nudge",
            K::NudgeContinue,
            herdd(),
        )
        .policy(policy(&[(K::NudgeContinue, Auto)]))
        .subject(restart_hold(true))
        .want(Refused("held"), Some(Auto), Some("held")),
        row(
            "herd's own hold refuses a restart that types its exit line",
            K::SessionRestart,
            herdd(),
        )
        .policy(policy(&[(K::SessionRestart, Auto)]))
        .subject(restart_hold(true))
        .want(Refused("held"), Some(Auto), Some("held")),
        row(
            "the owner's hold refuses herd's restart",
            K::SessionRestart,
            herdd(),
        )
        .policy(policy(&[(K::SessionRestart, Auto)]))
        .subject(held(false))
        .want(Refused("held"), Some(Auto), Some("held")),
        row(
            "herd's restart through its own hold is capped",
            K::SessionRestart,
            herdd(),
        )
        .policy({
            let mut p = policy(&[(K::SessionRestart, Auto)]);
            p.caps = BTreeMap::from([(K::SessionRestart, CapCfg { per_session: 1 })]);
            p
        })
        .subject(restart_hold(false))
        .cap_used(1)
        .want(Refused("cap"), Some(Auto), Some("cap")),
        row(
            "herd's restart through its own hold waits while paused",
            K::SessionRestart,
            herdd(),
        )
        .policy(policy(&[(K::SessionRestart, Auto)]))
        .subject(restart_hold(false))
        .paused()
        .want(Suggested, Some(Auto), Some("paused")),
        row(
            "a guarded session caps herdd's nudge at click",
            K::NudgeContinue,
            herdd(),
        )
        .policy(policy(&[(K::NudgeContinue, Auto)]))
        .subject(Subject {
            guard: Some(GuardMode::Guarded),
            typing: true,
            ..Subject::default()
        })
        .want(Suggested, Some(Click), None),
        row(
            "the owner's own request is a guarded session's click",
            K::NudgeContinue,
            owner_web(),
        )
        .policy(policy(&[(K::NudgeContinue, Auto)]))
        .subject(Subject {
            guard: Some(GuardMode::Guarded),
            typing: true,
            ..Subject::default()
        })
        .want(Approved, Some(Auto), None),
        // Step 5: deny and caps.
        row("denied repository refuses", K::NudgeCi, herdd())
            .policy({
                let mut p = policy(&[(K::NudgeCi, Auto)]);
                p.deny.repos = vec!["example-org/infra".into()];
                p
            })
            .subject(Subject {
                repo: Some("example-org/infra"),
                ..Subject::default()
            })
            .want(Refused("deny_list"), Some(Auto), Some("deny_list")),
        row(
            "a grant naming the denied repository lifts the deny",
            K::NudgeCi,
            herdd(),
        )
        .policy({
            let mut p = acked();
            p.deny.repos = vec!["example-org/infra".into()];
            p
        })
        .subject(Subject {
            repo: Some("example-org/infra"),
            ..Subject::default()
        })
        .grants(vec![GrantView {
            repo: Some("example-org/infra".into()),
            ..grant(&[K::NudgeCi], Auto)
        }])
        .want(Approved, Some(Auto), None),
        row(
            "deny refuses the owner on web",
            K::SessionStart,
            owner_web(),
        )
        .policy({
            let mut p = acked();
            p.deny.repos = vec!["example-org/infra".into()];
            p
        })
        .subject(Subject {
            repo: Some("example-org/infra"),
            ..Subject::default()
        })
        .want(Refused("deny_list"), Some(Click), Some("deny_list")),
        row("exhausted cap refuses", K::NudgeContinue, herdd())
            .policy(policy(&[(K::NudgeContinue, Auto)]))
            .cap_used(2)
            .want(Refused("cap"), Some(Auto), Some("cap")),
        row("cap not reached runs", K::NudgeContinue, herdd())
            .policy(policy(&[(K::NudgeContinue, Auto)]))
            .cap_used(1)
            .want(Approved, Some(Auto), None),
        row("a lowered cap counts", K::NudgeContinue, herdd())
            .policy({
                let mut p = policy(&[(K::NudgeContinue, Auto)]);
                p.caps = BTreeMap::from([(K::NudgeContinue, CapCfg { per_session: 1 })]);
                p
            })
            .cap_used(1)
            .want(Refused("cap"), Some(Auto), Some("cap")),
        // Step 6: the owner on web.
        row(
            "owner on web runs a click kind",
            K::SessionStart,
            owner_web(),
        )
        .want(Approved, Some(Click), None),
        row("owner on web runs a suggest kind", K::NudgeCi, owner_web()).want(
            Approved,
            Some(Suggest),
            None,
        ),
        row("owner on web runs observe", K::NudgeCi, owner_web())
            .policy(policy(&[(K::NudgeCi, Observe)]))
            .want(Approved, Some(Observe), None),
        row("owner on web does not run off", K::NudgeCi, owner_web())
            .policy(policy(&[(K::NudgeCi, Off)]))
            .want(Refused("level_off"), Some(Off), Some("level_off")),
        row(
            "owner on the socket is not the click",
            K::SessionStart,
            owner_socket(),
        )
        .want(Suggested, Some(Click), None),
        // Step 7: pause.
        row("paused: an auto act is suggested", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Auto)]))
            .paused()
            .want(Suggested, Some(Auto), Some("paused")),
        row(
            "paused: the owner's own request is suggested",
            K::SessionStart,
            owner_web(),
        )
        .paused()
        .want(Suggested, Some(Click), Some("paused")),
        row("paused: a refusal stays a refusal", K::NudgeCi, herdd())
            .policy(policy(&[(K::NudgeCi, Off)]))
            .paused()
            .want(Refused("level_off"), Some(Off), Some("level_off")),
        row(
            "paused: a kind without a level is suggested",
            K::RuleExec,
            herdd(),
        )
        .paused()
        .want(Suggested, None, Some("paused")),
        row("a kind without a level runs", K::PaneFocus, owner_socket()).want(Approved, None, None),
        // The owner's move, swap and resize of a pane have no level either.
        row("the owner's pane.move runs", K::PaneMove, owner_web()).want(Approved, None, None),
        row("the owner's pane.swap runs", K::PaneSwap, owner_web()).want(Approved, None, None),
        row("the owner's pane.resize runs", K::PaneResize, owner_web()).want(Approved, None, None),
        row("a record kind is not paused", K::ItemSet, planner())
            .paused()
            .want(Approved, None, None),
    ]
}

#[test]
fn decide_table() {
    assert_eq!(
        LEVEL_SET,
        LevelSet::Five,
        "the table is written for the five levels"
    );
    let mut failures = Vec::new();
    for r in rows() {
        let input = DecideInput {
            kind: r.kind,
            caller: r.caller,
            subject: r.subject,
            policy: r.policy.as_ref(),
            public_auto: r.public_auto,
            grants: &r.grants,
            paused: r.paused,
            cap_used: r.cap_used,
        };
        let d = decide(&input);
        let got = (d.as_, d.level, d.reason.as_deref());
        let want = (r.want_as, r.want_level, r.want_reason);
        if got != want {
            failures.push(format!(
                "{}: got {got:?}, want {want:?}; trace {}",
                r.name, d.trace
            ));
        }
        // Every decision has a trace that starts at the compiled layer and ends at pause.
        let t = d.trace.as_array().expect("trace is an array");
        assert_eq!(t.first().unwrap()["layer"], "compiled", "{}", r.name);
        assert_eq!(t.last().unwrap()["layer"], "pause", "{}", r.name);
    }
    assert!(
        failures.is_empty(),
        "{} rows failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn trace_has_the_shape_of_wire_md_policy_show() {
    let p = policy(&[(K::NudgeComments, Level::Auto)]);
    let d = decide(&DecideInput {
        kind: K::NudgeComments,
        caller: herdd(),
        subject: public_repo(),
        policy: Some(&p),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    });
    let want = serde_json::json!([
        {"layer":"compiled","level":"suggest"},
        {"layer":"profile","level":"auto","file":"policy.toml","acknowledged":true},
        {"layer":"grants","none":true},
        {"layer":"cap","level":"click","why":"public repository: comment nudges stay at click"},
        {"layer":"pause","paused":false}
    ]);
    assert_eq!(d.trace, want);
}

#[test]
fn compiled_defaults_and_maxima_are_wire_md_section_8() {
    for kind in CommandKind::ALL {
        let leveled = kind.class() == CommandClass::Act
            && !matches!(
                kind,
                K::RuleExec
                    | K::PaneFocus
                    | K::PaneMove
                    | K::PaneSwap
                    | K::PaneResize
                    | K::PaneReply
                    | K::PaneAnswer
            );
        assert_eq!(compiled_default(*kind).is_some(), leveled, "{kind}");
        assert_eq!(compiled_max(*kind).is_some(), leveled, "{kind}");
        if !leveled {
            continue;
        }
        let want = if *kind == K::Merge {
            Level::Off
        } else if CLICK_DEFAULT_KINDS.contains(kind) {
            Level::Click
        } else {
            Level::Suggest
        };
        assert_eq!(compiled_default(*kind), Some(want), "{kind}");
        let max = if *kind == K::Merge {
            Level::Click
        } else {
            Level::Auto
        };
        assert_eq!(compiled_max(*kind), Some(max), "{kind}");
        // With three levels nothing starts at click.
        let three = compiled_default_in(LevelSet::Three, *kind).unwrap();
        assert!(matches!(three, Level::Off | Level::Suggest), "{kind}");
    }
    assert_eq!(
        CLICK_DEFAULT_KINDS,
        &[
            K::SessionStart,
            K::SessionClose,
            K::PrSessionStart,
            K::SessionWake,
            K::PrMerge
        ]
    );
}

#[test]
fn the_example_policy_starts_planners_spawns_at_auto_and_the_rest_at_click() {
    // The shipped policy sets session.start to auto, so a planner's
    // spawn runs without asking; session.close, pr_session.start, session.wake and pr.merge
    // keep an approve button. The compiled default stays click for all five.
    let text = std::fs::read_to_string(herd_testkit::example_profile_dir().join("policy.toml"))
        .expect("read the example policy");
    let p = parse_policy(&text).expect("the example policy is valid");
    for kind in CLICK_DEFAULT_KINDS {
        let (level, as_) = if *kind == K::SessionStart {
            (Level::Auto, DecidedAs::Approved)
        } else {
            (Level::Click, DecidedAs::Suggested)
        };
        assert_eq!(p.levels.get(kind), Some(&level), "{kind}");
        let d = decide(&DecideInput {
            kind: *kind,
            caller: planner(),
            subject: Subject::default(),
            policy: Some(&p),
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        });
        assert_eq!((d.as_, d.level), (as_, Some(level)), "{kind}");
        assert_eq!(
            compiled_default(*kind),
            Some(Level::Click),
            "unacknowledged default of {kind}"
        );
    }
    // The reserved kind is left at its compiled default, off.
    assert_eq!(p.levels.get(&K::Merge), None);
}

#[test]
fn session_start_runs_at_auto_only_for_a_planner() {
    // A planner's `herd spawn` runs at auto. Every other caller of
    // session.start stops at click: a local process (which may be a worker that dropped its
    // pane context, or a command rule's own herd call), herdd and the owner on the socket.
    // The owner's own web request is the click and keeps the file's level.
    let p = policy(&[
        (K::SessionStart, Level::Auto),
        (K::SessionClose, Level::Auto),
    ]);
    let local = Caller {
        actor: ActorKind::Local,
        channel: Channel::Socket,
        role: None,
    };
    let worker = Caller {
        actor: ActorKind::Session,
        channel: Channel::Socket,
        role: Some(Role::Worker),
    };
    let run = |kind: CommandKind, caller: Caller| {
        decide(&DecideInput {
            kind,
            caller,
            subject: Subject::default(),
            policy: Some(&p),
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        })
    };
    let d = run(K::SessionStart, planner());
    assert_eq!((d.as_, d.level), (DecidedAs::Approved, Some(Level::Auto)));
    let d = run(K::SessionStart, owner_web());
    assert_eq!((d.as_, d.level), (DecidedAs::Approved, Some(Level::Auto)));
    for caller in [local, worker, herdd(), owner_socket()] {
        let d = run(K::SessionStart, caller);
        assert_eq!(
            (d.as_, d.level),
            (DecidedAs::Suggested, Some(Level::Click)),
            "{caller:?}"
        );
        assert!(
            d.trace.to_string().contains("only for a planner session"),
            "{}",
            d.trace
        );
    }
    // A grant to auto is capped the same way.
    let g = [grant(&[K::SessionStart], Level::Auto)];
    let low = policy(&[(K::SessionStart, Level::Click)]);
    let d = decide(&DecideInput {
        kind: K::SessionStart,
        caller: local,
        subject: Subject::default(),
        policy: Some(&low),
        public_auto: false,
        grants: &g,
        paused: false,
        cap_used: None,
    });
    assert_eq!((d.as_, d.level), (DecidedAs::Suggested, Some(Level::Click)));
    // Only session.start is capped: the other kinds follow the file for any caller.
    let d = run(K::SessionClose, local);
    assert_eq!((d.as_, d.level), (DecidedAs::Approved, Some(Level::Auto)));
}

fn local() -> Caller {
    Caller {
        actor: ActorKind::Local,
        channel: Channel::Socket,
        role: None,
    }
}

/// `p` with `[local] start = "auto"`.
fn opted_in(mut p: PolicyToml) -> PolicyToml {
    p.local.start = Level::Auto;
    p
}

#[test]
fn a_local_start_runs_at_the_policy_level_only_when_the_profile_opts_in() {
    // `[local] start = "auto"` lifts the `click` cap on a local caller's
    // session.start, so the owner's shell (`herd plan|spawn|desk`, also with --resume) runs at
    // the level of [levels] and grants. Off, the default, nothing changes. Everything else in
    // decide() stays: the file's off and observe, the deny list, the composer, pause.
    use DecidedAs::*;
    use Level::*;
    let off = policy(&[(K::SessionStart, Auto)]);
    let on = opted_in(off.clone());
    assert_eq!(PolicyToml::default().local.start, Click, "off by default");
    let run = |caller: Caller, p: Option<&PolicyToml>, subject: Subject<'static>| {
        decide(&DecideInput {
            kind: K::SessionStart,
            caller,
            subject,
            policy: p,
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        })
    };
    let spool = Caller {
        channel: Channel::Spool,
        ..local()
    };
    for caller in [local(), spool] {
        // Off: the `click` cap.
        let d = run(caller, Some(&off), Subject::default());
        assert_eq!((d.as_, d.level), (Suggested, Some(Click)), "{caller:?}");
        assert!(
            d.trace.to_string().contains("only for a planner session"),
            "{}",
            d.trace
        );
        // On: the policy level, and the trace says why.
        let d = run(caller, Some(&on), Subject::default());
        assert_eq!((d.as_, d.level), (Approved, Some(Auto)), "{caller:?}");
        assert!(
            d.trace
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["layer"] == "local"
                    && t["level"] == "auto"
                    && t["why"].as_str().unwrap().contains("is not capped")),
            "{}",
            d.trace
        );
    }
    // On, the level is the file's: below auto it stays where the file puts it.
    for (file, want) in [
        (Click, (Suggested, Some(Click))),
        (Suggest, (Suggested, Some(Suggest))),
        (Observe, (Observed, Some(Observe))),
        (Off, (Refused("level_off"), Some(Off))),
    ] {
        let p = opted_in(policy(&[(K::SessionStart, file)]));
        let d = run(local(), Some(&p), Subject::default());
        assert_eq!((d.as_, d.level), want, "file {file}");
        assert!(
            !d.trace.to_string().contains("is not capped"),
            "{}",
            d.trace
        );
    }
    // A grant raises a local start as it raises any caller's (step 3).
    let low = opted_in(policy(&[(K::SessionStart, Click)]));
    let g = [grant(&[K::SessionStart], Auto)];
    let d = decide(&DecideInput {
        kind: K::SessionStart,
        caller: local(),
        subject: Subject::default(),
        policy: Some(&low),
        public_auto: false,
        grants: &g,
        paused: false,
        cap_used: None,
    });
    assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
    // Without an acknowledged profile there is no key to read: the compiled click.
    let d = run(local(), None, Subject::default());
    assert_eq!((d.as_, d.level), (Suggested, Some(Click)));
    // The deny list still refuses, and so does a harness version without a composer.
    let mut denied = on.clone();
    denied.deny.repos = vec!["example-org/infra".into()];
    let d = run(
        local(),
        Some(&denied),
        Subject {
            repo: Some("example-org/infra"),
            ..Subject::default()
        },
    );
    assert_eq!(
        (d.as_, d.reason.as_deref()),
        (Refused("deny_list"), Some("deny_list"))
    );
    let d = run(
        local(),
        Some(&on),
        Subject {
            typing_without_composer: true,
            ..Subject::default()
        },
    );
    assert_eq!(d.as_, Refused("no_composer"));
    // Pause still stops it.
    let d = decide(&DecideInput {
        kind: K::SessionStart,
        caller: local(),
        subject: Subject::default(),
        policy: Some(&on),
        public_auto: false,
        grants: &[],
        paused: true,
        cap_used: None,
    });
    assert_eq!((d.as_, d.reason.as_deref()), (Suggested, Some("paused")));
}

#[test]
fn the_local_opt_in_gives_no_session_rule_or_herdd_anything() {
    // `[local] start = "auto"` lifts the cap for actor `local` only. A session of every role
    // (also one herd does not manage), a rule, herdd and the owner on the socket keep the
    // `click` cap; the planner keeps its auto and the owner on the web stays the click, on
    // or off.
    use DecidedAs::*;
    use Level::*;
    let off = policy(&[(K::SessionStart, Auto)]);
    let on = opted_in(off.clone());
    let session = |role: Option<Role>| Caller {
        actor: ActorKind::Session,
        channel: Channel::Socket,
        role,
    };
    let rule = Caller {
        actor: ActorKind::Rule,
        channel: Channel::Rule,
        role: None,
    };
    let run = |caller: Caller, p: &PolicyToml| {
        decide(&DecideInput {
            kind: K::SessionStart,
            caller,
            subject: Subject::default(),
            policy: Some(p),
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        })
    };
    for p in [&off, &on] {
        for caller in [
            session(Some(Role::Worker)),
            session(Some(Role::Reviewer)),
            session(Some(Role::Desk)),
            session(Some(Role::Routine)),
            session(None),
            rule,
            herdd(),
            owner_socket(),
        ] {
            let d = run(caller, p);
            assert_eq!(
                (d.as_, d.level),
                (Suggested, Some(Click)),
                "{caller:?}, local.start {}",
                p.local.start
            );
        }
        let d = run(planner(), p);
        assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
        let d = run(owner_web(), p);
        assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
        // The owner's web request runs at click too: the request is the click.
        let d = run(owner_web(), &opted_in(policy(&[(K::SessionStart, Click)])));
        assert_eq!((d.as_, d.level), (Approved, Some(Click)));
    }
}

#[test]
fn pr_session_start_follows_its_level_for_a_local_caller_on_or_off() {
    // The cap never applied to pr_session.start for a local caller (only session.start): it runs at
    // its [levels] value, "click" in the example, for every caller the rights allow. The
    // `[local] start` key changes nothing for it, and the public-repository cap on task
    // comments stays.
    use DecidedAs::*;
    use Level::*;
    for file in [Click, Auto] {
        let off = policy(&[(K::PrSessionStart, file)]);
        let on = opted_in(off.clone());
        for p in [&off, &on] {
            for caller in [local(), planner()] {
                let d = decide(&DecideInput {
                    kind: K::PrSessionStart,
                    caller,
                    subject: Subject::default(),
                    policy: Some(p),
                    public_auto: false,
                    grants: &[],
                    paused: false,
                    cap_used: None,
                });
                let want = if file == Auto { Approved } else { Suggested };
                assert_eq!((d.as_, d.level), (want, Some(file)), "{caller:?} {file}");
            }
        }
        let d = decide(&DecideInput {
            kind: K::PrSessionStart,
            caller: local(),
            subject: Subject {
                comments: true,
                ..public_repo()
            },
            policy: Some(&on),
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        });
        assert_eq!((d.as_, d.level), (Suggested, Some(Click)), "{file}");
    }
}

#[test]
fn local_start_takes_click_or_auto() {
    let p = parse_policy("schema = 0\n").unwrap();
    assert_eq!(p.local.start, Level::Click);
    let p = parse_policy("schema = 0\n[local]\nstart = \"auto\"\n").unwrap();
    assert_eq!(p.local.start, Level::Auto);
    for bad in ["suggest", "observe", "off"] {
        let e = parse_policy(&format!("schema = 0\n[local]\nstart = \"{bad}\"\n")).expect_err(bad);
        assert_eq!(e[0].key.as_deref(), Some("local.start"), "{bad}");
        assert!(e[0].message.contains("click or auto"), "{}", e[0].message);
    }
    let e = parse_policy("schema = 0\n[local]\nstrat = \"auto\"\n").expect_err("unknown key");
    assert_eq!(e[0].suggestion.as_deref(), Some("start"), "{:?}", e[0]);
}

#[test]
fn dispatch_next_has_its_own_level_and_leaves_the_start_ceiling_alone() {
    // `dispatch.next` starts a worker at its own level: `suggest` unless the acknowledged
    // policy or a grant (an away window opened for new work) says more, up to `auto`. The
    // `click` ceiling of `session.start` is untouched by it: herdd's own `session.start`
    // still stops at `click` under the same policy and grant.
    use DecidedAs::*;
    use Level::*;
    let run = |kind: CommandKind, p: Option<&PolicyToml>, grants: &[GrantView], paused: bool| {
        decide(&DecideInput {
            kind,
            caller: herdd(),
            subject: Subject::default(),
            policy: p,
            public_auto: false,
            grants,
            paused,
            cap_used: None,
        })
    };
    // The policy has a `[dispatch]` table that sets `max_workers`: without one herd starts
    // nothing by itself (the test below).
    let acked = dispatching(PolicyToml::default(), 2);
    let d = run(K::DispatchNext, Some(&acked), &[], false);
    assert_eq!((d.as_, d.level), (Suggested, Some(Suggest)));
    let window = [grant(&[K::DispatchNext, K::SessionStart], Auto)];
    let d = run(K::DispatchNext, Some(&acked), &window, false);
    assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
    let d = run(K::SessionStart, Some(&acked), &window, false);
    assert_eq!((d.as_, d.level), (Suggested, Some(Click)));
    // The file's level, in both directions; `off` and `observe` win over a window.
    let auto = dispatching(
        policy(&[(K::DispatchNext, Auto), (K::SessionStart, Auto)]),
        2,
    );
    let d = run(K::DispatchNext, Some(&auto), &[], false);
    assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
    let d = run(K::SessionStart, Some(&auto), &[], false);
    assert_eq!((d.as_, d.level), (Suggested, Some(Click)));
    let observe = policy(&[(K::DispatchNext, Observe)]);
    let d = run(K::DispatchNext, Some(&observe), &window, false);
    assert_eq!((d.as_, d.level), (Observed, Some(Observe)));
    let off = policy(&[(K::DispatchNext, Off)]);
    let d = run(K::DispatchNext, Some(&off), &window, false);
    assert_eq!(d.as_, Refused("level_off"));
    // Paused, nothing runs; and without an acknowledged profile a window raises nothing.
    let d = run(K::DispatchNext, Some(&auto), &[], true);
    assert_eq!((d.as_, d.reason.as_deref()), (Suggested, Some("paused")));
    let d = run(K::DispatchNext, None, &window, false);
    assert_eq!((d.as_, d.level), (Suggested, Some(Suggest)));
    // The deny list holds for a dispatch as for any act on a repository.
    let mut denied = auto.clone();
    denied.deny.repos = vec!["example-org/app".into()];
    let d = decide(&DecideInput {
        kind: K::DispatchNext,
        caller: herdd(),
        subject: Subject {
            repo: Some("example-org/app"),
            ..Subject::default()
        },
        policy: Some(&denied),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    });
    assert_eq!(d.as_, Refused("deny_list"));
}

/// The mistake this catches: `auto` for `dispatch.next` starting whatever is ready. An item
/// that waits for nothing is ready the moment anyone makes it (a shell, a planner, a note
/// written in the plan folder), so at `auto` making an item was a start with no click, which
/// `session.start` gives none of them. Only an item that a merge herd watched led to runs by
/// itself; the rest stop at `click`.
#[test]
fn a_dispatch_no_watched_merge_led_to_stops_at_click() {
    use DecidedAs::*;
    use Level::*;
    let run = |caller: Caller, bare: bool, p: &PolicyToml, grants: &[GrantView]| {
        decide(&DecideInput {
            kind: K::DispatchNext,
            caller,
            subject: Subject {
                bare,
                ..Subject::default()
            },
            policy: Some(p),
            public_auto: false,
            grants,
            paused: false,
            cap_used: None,
        })
    };
    let auto = dispatching(policy(&[(K::DispatchNext, Auto)]), 2);
    let plain = dispatching(PolicyToml::default(), 2);
    let window = [grant(&[K::DispatchNext], Auto)];
    // From the file's level and from a window for new work alike.
    for (p, grants) in [(&auto, &[][..]), (&plain, &window[..])] {
        let d = run(herdd(), false, p, grants);
        assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
        let d = run(herdd(), true, p, grants);
        assert_eq!((d.as_, d.level), (Suggested, Some(Click)));
        let caps: Vec<&str> = cap_lines(&d);
        assert_eq!(caps.len(), 1, "one ceiling, one line: {}", d.trace);
        assert!(
            caps[0].contains("depends on"),
            "the trace says why: {caps:?}"
        );
    }
    // Below `auto` there is nothing to cap, and the owner's own request is the click.
    let d = run(herdd(), true, &PolicyToml::default(), &[]);
    assert_eq!((d.as_, d.level), (Suggested, Some(Suggest)));
    let d = run(owner_web(), true, &auto, &[]);
    assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
    // The flag means nothing for another kind.
    let start = policy(&[(K::SessionStart, Auto)]);
    let d = decide(&DecideInput {
        kind: K::SessionStart,
        caller: planner(),
        subject: Subject {
            bare: true,
            ..Subject::default()
        },
        policy: Some(&start),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    });
    assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
}

/// The `why` of every `cap` line of a decision's trace, in order.
fn cap_lines(d: &herd_profile::policy::Decision) -> Vec<&str> {
    d.trace
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["layer"] == "cap")
        .filter_map(|t| t["why"].as_str())
        .collect()
}

/// The mistake this catches: a `[dispatch]` table with no limit meaning "start as many as are
/// ready". herd starts an item by itself only when the approved policy's `[dispatch]` table
/// sets `max_workers` to 1 or more. Without the table, with an empty one, with `max_workers
/// = 0` or with only `max_workers_per_plan`, a `dispatch.next` from anyone but the owner on
/// the board stops at `click`, and the trace says so in a line of its own.
#[test]
fn herd_starts_by_itself_only_when_the_dispatch_table_sets_max_workers() {
    use DecidedAs::*;
    use Level::*;
    let run = |caller: Caller, bare: bool, p: &PolicyToml, grants: &[GrantView], paused: bool| {
        decide(&DecideInput {
            kind: K::DispatchNext,
            caller,
            subject: Subject {
                bare,
                ..Subject::default()
            },
            policy: Some(p),
            public_auto: false,
            grants,
            paused,
            cap_used: None,
        })
    };
    let table = |max_workers: u32, max_workers_per_plan: u32| {
        Some(DispatchCfg {
            max_workers,
            max_workers_per_plan,
        })
    };
    let window = [grant(&[K::DispatchNext], Auto)];
    let local = Caller {
        actor: ActorKind::Local,
        channel: Channel::Socket,
        role: None,
    };
    // (the table, whether herd may start by itself)
    let rows = [
        (None, false),
        (table(0, 0), false),
        (table(0, 3), false),
        (table(1, 0), true),
        (table(4, 2), true),
    ];
    for (dispatch, starts) in rows {
        // `auto` from the file, and from a window for new work.
        let mut by_file = policy(&[(K::DispatchNext, Auto)]);
        by_file.dispatch = dispatch;
        let by_window = PolicyToml {
            dispatch,
            ..PolicyToml::default()
        };
        for (p, grants) in [(&by_file, &[][..]), (&by_window, &window[..])] {
            // herdd files it; `herd policy show` asks as a `local` caller.
            for caller in [herdd(), local] {
                let d = run(caller, false, p, grants, false);
                let caps = cap_lines(&d);
                if starts {
                    assert_eq!((d.as_, d.level), (Approved, Some(Auto)), "{dispatch:?}");
                    assert!(caps.is_empty(), "{dispatch:?}: {caps:?}");
                } else {
                    assert_eq!((d.as_, d.level), (Suggested, Some(Click)), "{dispatch:?}");
                    assert_eq!(caps.len(), 1, "{dispatch:?}: {caps:?}");
                    assert!(caps[0].contains("max_workers"), "{caps:?}");
                }
                // Paused, what would run waits with reason `paused`; a card is a card.
                let d = run(caller, false, p, grants, true);
                assert_eq!(d.as_, Suggested);
                assert_eq!(d.reason.as_deref(), starts.then_some("paused"));
            }
            // The owner's own request on the board is the click, with or without a limit.
            let d = run(owner_web(), false, p, grants, false);
            assert_eq!((d.as_, d.level), (Approved, Some(Auto)), "{dispatch:?}");
            assert!(cap_lines(&d).is_empty(), "{dispatch:?}");
        }
        // Below `auto` there is nothing to cap, and `off` and `observe` stay what they are.
        for (level, want) in [
            (Suggest, Suggested),
            (Click, Suggested),
            (Observe, Observed),
            (Off, Refused("level_off")),
        ] {
            let mut p = policy(&[(K::DispatchNext, level)]);
            p.dispatch = dispatch;
            let d = run(herdd(), false, &p, &[], false);
            assert_eq!(
                (d.as_, d.level),
                (want, Some(level)),
                "{dispatch:?} {level}"
            );
            assert!(cap_lines(&d).is_empty(), "{dispatch:?} {level}");
        }
    }
    // Both ceilings at once: each has its line, so setting a limit hides no other reason.
    let mut p = policy(&[(K::DispatchNext, Auto)]);
    p.dispatch = table(0, 0);
    let d = run(herdd(), true, &p, &[], false);
    assert_eq!((d.as_, d.level), (Suggested, Some(Click)));
    let caps = cap_lines(&d);
    assert_eq!(caps.len(), 2, "{caps:?}");
    assert!(caps[0].contains("max_workers") && caps[1].contains("depends on"));
    // The line names the case: no table, or a table without the limit.
    p.dispatch = None;
    let d = run(herdd(), false, &p, &[], false);
    assert!(
        cap_lines(&d)[0].contains("no [dispatch] table"),
        "{}",
        d.trace
    );
    p.dispatch = table(0, 3);
    let d = run(herdd(), false, &p, &[], false);
    assert!(
        cap_lines(&d)[0].contains("[dispatch] sets no max_workers"),
        "{}",
        d.trace
    );
    // The limit means nothing for another kind.
    let start = policy(&[(K::SessionStart, Auto)]);
    let d = decide(&DecideInput {
        kind: K::SessionStart,
        caller: planner(),
        subject: Subject::default(),
        policy: Some(&start),
        public_auto: false,
        grants: &[],
        paused: false,
        cap_used: None,
    });
    assert_eq!((d.as_, d.level), (Approved, Some(Auto)));
}

#[test]
fn the_dispatch_table_is_absent_unless_written_and_its_limits_default_to_none() {
    // No table: herdd files no `dispatch.next`. The compiled policy has none either.
    let p = parse_policy("schema = 0\n").unwrap();
    assert_eq!(p.dispatch, None);
    assert_eq!(PolicyToml::default().dispatch, None);
    // The table alone switches the cards on; it sets no limit, so herd starts nothing by
    // itself.
    let p = parse_policy("schema = 0\n[dispatch]\n").unwrap();
    let d = p.dispatch.expect("the table is there");
    assert_eq!((d.max_workers, d.max_workers_per_plan), (0, 0));
    let p = parse_policy("schema = 0\n[dispatch]\nmax_workers = 4\nmax_workers_per_plan = 2\n")
        .unwrap();
    let d = p.dispatch.expect("the table is there");
    assert_eq!((d.max_workers, d.max_workers_per_plan), (4, 2));
    let e = parse_policy("schema = 0\n[dispatch]\nmax_worker = 4\n").expect_err("unknown key");
    assert_eq!(
        e[0].suggestion.as_deref(),
        Some("max_workers"),
        "{:?}",
        e[0]
    );
    assert!(parse_policy("schema = 0\n[dispatch]\nmax_workers = -1\n").is_err());
    assert!(parse_policy("schema = 0\n[dispatch]\nmax_workers = \"two\"\n").is_err());
    // The example profile shows the table commented out: copying it turns nothing on.
    let example =
        std::fs::read_to_string(herd_testkit::example_profile_dir().join("policy.toml")).unwrap();
    assert_eq!(parse_policy(&example).unwrap().dispatch, None);
    let on = example
        .replace("# [dispatch]", "[dispatch]")
        .replace("# max_workers", "max_workers");
    let d = parse_policy(&on)
        .unwrap()
        .dispatch
        .expect("uncommented, the example's table parses");
    assert!(
        d.max_workers > 0,
        "the example shows a small limit: uncommented, herd may start that many by itself"
    );
}

#[test]
fn pr_merge_runs_at_auto_only_when_herd_filed_it_and_no_hard_stop_is_in_play() {
    // Default click: a card, whoever files it.
    let input = |caller: Caller, p: Option<&PolicyToml>, hard_stop: Option<&'static str>| {
        decide(&DecideInput {
            kind: K::PrMerge,
            caller,
            subject: Subject {
                repo: Some("example-org/app"),
                hard_stop,
                ..Subject::default()
            },
            policy: p,
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        })
    };
    let d = input(herdd(), None, None);
    assert_eq!((d.as_, d.level), (DecidedAs::Suggested, Some(Level::Click)));
    // At auto in the file, herd's own filing runs.
    let p = policy(&[(K::PrMerge, Level::Auto)]);
    let d = input(herdd(), Some(&p), None);
    assert_eq!((d.as_, d.level), (DecidedAs::Approved, Some(Level::Auto)));
    // Anyone else's request waits for the click, with its line.
    for caller in [owner_socket(), planner()] {
        let d = input(caller, Some(&p), None);
        assert_eq!((d.as_, d.level), (DecidedAs::Suggested, Some(Level::Click)));
        assert!(d
            .trace
            .to_string()
            .contains("pr.merge runs at auto only when herd files it"));
    }
    // A hard stop in play caps herd's own filing too, and says which.
    let why = "example-org/app#12 changes .github/workflows/ci.yml at 9f2c1ab, a hard stop";
    let d = input(herdd(), Some(&p), Some(why));
    assert_eq!((d.as_, d.level), (DecidedAs::Suggested, Some(Level::Click)));
    let caps: Vec<_> = d
        .trace
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["layer"] == "cap")
        .collect();
    assert_eq!(caps.len(), 1, "{}", d.trace);
    assert_eq!(caps[0]["hard_stop"], why);
    // The owner's own request on the board is the click: it runs, hard stop or not.
    let d = input(owner_web(), Some(&p), Some(why));
    assert_eq!(d.as_, DecidedAs::Approved);
    // Off in the file: refused, whoever asks.
    let off = policy(&[(K::PrMerge, Level::Off)]);
    assert_eq!(
        input(herdd(), Some(&off), None).as_,
        DecidedAs::Refused("level_off")
    );
}

#[test]
fn pr_merge_of_an_item_the_owner_took_over_waits_for_the_owner_and_the_owner_merges() {
    let p = policy(&[(K::PrMerge, Level::Auto)]);
    let input = |caller: Caller, taken_over: Option<&'static str>| {
        decide(&DecideInput {
            kind: K::PrMerge,
            caller,
            subject: Subject {
                repo: Some("example-org/app"),
                taken_over,
                ..Subject::default()
            },
            policy: Some(&p),
            public_auto: false,
            grants: &[],
            paused: false,
            cap_used: None,
        })
    };
    // Nobody holds a session of the item: herd's own filing runs at auto.
    let d = input(herdd(), None);
    assert_eq!((d.as_, d.level), (DecidedAs::Approved, Some(Level::Auto)));
    // The owner holds one: herd's own filing waits for the click, and the trace says why.
    let d = input(herdd(), Some("fixing the config by hand"));
    assert_eq!((d.as_, d.level), (DecidedAs::Suggested, Some(Level::Click)));
    let caps: Vec<_> = d
        .trace
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["layer"] == "cap")
        .collect();
    assert_eq!(caps.len(), 1, "{}", d.trace);
    assert_eq!(caps[0]["taken_over"], "fixing the config by hand");
    // The owner's own request on the board is the click: it runs.
    let d = input(owner_web(), Some("fixing the config by hand"));
    assert_eq!(d.as_, DecidedAs::Approved);
}
