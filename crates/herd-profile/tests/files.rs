//! profile.toml, policy.toml, rules.toml: unknown keys with a suggestion (P2), defaults,
//! bounds, path characters.

use herd_profile::files::{parse_policy, parse_profile, parse_rules, ProfileError};
use herd_protocol::{CommandKind, Level, PermMode, Role};

const MIN: &str = r#"
schema = 0
name = "example"
[paths]
repos_root = "/home/user/repos"
worktrees_root = "/home/user/worktrees"
[watch]
herdr_session = "default"
"#;

fn one(e: Result<impl std::fmt::Debug, Vec<ProfileError>>) -> ProfileError {
    let e = e.expect_err("must be refused");
    assert!(!e.is_empty());
    e[0].clone()
}

#[test]
fn a_minimal_profile_has_every_default() {
    let p = parse_profile(MIN).unwrap();
    assert_eq!(p.watch.herdr_poll_ms, 1000);
    assert_eq!(p.watch.herdr_socket, "");
    assert_eq!(p.web.port, 4848);
    assert_eq!(p.paths.worker_cwd(), "/home/user/repos");
    assert_eq!(
        p.roles.get(Role::Worker).allowed("claude"),
        Some(PermMode::Reviewed)
    );
    // Codex offers only `unattended`, never a default: no compiled Codex entry.
    assert_eq!(p.roles.get(Role::Reviewer).allowed("codex"), None);
    assert_eq!(
        p.roles.get(Role::Reviewer).allowed("claude"),
        Some(PermMode::Ask)
    );
    assert_eq!(p.roles.get(Role::Routine).max_minutes, Some(30));
    assert_eq!(p.git.branch_template, "{user}/{ticket_lower}-{slug}");
    assert_eq!(p.tickets.kind, "none");
}

#[test]
fn unknown_key_is_refused_with_a_suggestion() {
    let e = one(parse_profile(&format!("{MIN}herdr_sockt = \"/x\"\n")));
    assert_eq!(e.file, "profile.toml");
    assert_eq!(e.key.as_deref(), Some("watch.herdr_sockt"));
    assert_eq!(e.suggestion.as_deref(), Some("herdr_socket"));
    assert!(e.to_string().contains("did you mean `herdr_socket`"), "{e}");

    let e = one(parse_profile(&format!(
        "{MIN}[roles.workr]\ndefault = \"claude\"\n"
    )));
    assert_eq!(e.key.as_deref(), Some("roles.workr"));
    assert_eq!(e.suggestion.as_deref(), Some("worker"));

    let e = one(parse_profile(
        &MIN.replace("schema = 0", "schema = 0\nnmae = \"x\""),
    ));
    assert_eq!(e.key.as_deref(), Some("nmae"));
    assert_eq!(e.suggestion.as_deref(), Some("name"));

    // A wrong kind name in [levels]: the value set suggests.
    let e = one(parse_policy(
        "schema = 0\n[levels]\n\"sesion.start\" = \"click\"\n",
    ));
    assert_eq!(e.suggestion.as_deref(), Some("session.start"));
    let e = one(parse_policy(
        "schema = 0\n[levels]\n\"session.start\" = \"clik\"\n",
    ));
    assert_eq!(e.suggestion.as_deref(), Some("click"));
    let e = one(parse_policy("schema = 0\n[cap]\n"));
    assert_eq!(e.suggestion.as_deref(), Some("caps"));
    let e = one(parse_rules(
        "schema = 0\n[[rule]]\nid = \"a\"\nevry = \"8h\"\n",
    ));
    assert_eq!(e.key.as_deref(), Some("rule.evry"));
    assert_eq!(e.suggestion.as_deref(), Some("every"));
}

#[test]
fn required_keys_and_schema() {
    let e = one(parse_profile(
        &MIN.replace("herdr_session = \"default\"", ""),
    ));
    assert_eq!(e.key.as_deref(), Some("watch.herdr_session"));
    let e = one(parse_profile(&MIN.replace("schema = 0", "schema = 1")));
    assert_eq!(e.key.as_deref(), Some("schema"));
    let e = one(parse_policy("schema = 2\n"));
    assert_eq!(e.key.as_deref(), Some("schema"));
}

#[test]
fn herdr_poll_ms_has_a_floor_of_250() {
    let at = |n: u64| parse_profile(&format!("{MIN}herdr_poll_ms = {n}\n"));
    assert!(at(250).is_ok());
    let e = one(at(249));
    assert_eq!(e.key.as_deref(), Some("watch.herdr_poll_ms"));
}

#[test]
fn path_values_refuse_quotes_backslashes_and_control_characters() {
    for bad in [
        r#"/home/user/a\"b"#,
        r"/home/user/a\\b",
        r"/home/user/a\nb",
        "relative",
    ] {
        let text = MIN.replace("\"/home/user/repos\"", &format!("\"{bad}\""));
        let e = one(parse_profile(&text));
        assert_eq!(e.key.as_deref(), Some("paths.repos_root"), "{bad}");
    }
    let e = one(parse_profile(&format!(
        "{MIN}herdr_socket = \"/run/a\\\"b.sock\"\n"
    )));
    assert_eq!(e.key.as_deref(), Some("watch.herdr_socket"));
}

#[test]
fn role_values() {
    let e = one(parse_profile(&format!(
        "{MIN}[roles.worker]\ndefault = \"codex\"\nallow = {{ claude = \"reviewed\" }}\n"
    )));
    assert_eq!(e.key.as_deref(), Some("roles.worker.default"));
    let e = one(parse_profile(&format!(
        "{MIN}[roles.worker]\nallow = {{ claude = \"revewed\" }}\n"
    )));
    assert_eq!(e.suggestion.as_deref(), Some("reviewed"));
    let e = one(parse_profile(&format!(
        "{MIN}[roles.worker]\nallow = {{ claude = \"ask\" }}\nmodels = {{ claude = \"-bad\" }}\n"
    )));
    assert_eq!(e.key.as_deref(), Some("roles.worker.models"));
}

#[test]
fn policy_values() {
    let p = parse_policy("schema = 0\n").unwrap();
    assert!(p.levels.is_empty());
    assert_eq!(
        p.caps
            .get(&CommandKind::NudgeComments)
            .map(|c| c.per_session),
        Some(3)
    );
    let p = parse_policy("schema = 0\n[levels]\n\"session.start\" = \"auto\"\n").unwrap();
    assert_eq!(p.levels.get(&CommandKind::SessionStart), Some(&Level::Auto));
    // A kind without a level cannot be given one.
    let e = one(parse_policy(
        "schema = 0\n[levels]\n\"rule.exec\" = \"auto\"\n",
    ));
    assert!(e.message.contains("no level"), "{e}");
    let e = one(parse_policy(
        "schema = 0\n[levels]\n\"item.set\" = \"auto\"\n",
    ));
    assert!(e.message.contains("no level"), "{e}");
    let e = one(parse_policy(
        "schema = 0\n[deny]\nrepos = [\"not a repo\"]\n",
    ));
    assert_eq!(e.key.as_deref(), Some("deny.repos[0]"));
}

#[test]
fn the_reviews_table_is_off_until_written_and_has_at_least_one_round() {
    assert_eq!(parse_policy("schema = 0\n").unwrap().reviews, None);
    let p = parse_policy("schema = 0\n[reviews]\n").unwrap();
    assert_eq!(p.reviews.map(|r| r.rounds), Some(2));
    let p = parse_policy("schema = 0\n[reviews]\nrounds = 3\n").unwrap();
    assert_eq!(p.reviews.map(|r| r.rounds), Some(3));
    let e = one(parse_policy("schema = 0\n[reviews]\nrounds = 0\n"));
    assert_eq!(e.key.as_deref(), Some("reviews.rounds"));
    let e = one(parse_policy("schema = 0\n[reviews]\nround = 1\n"));
    assert!(e.message.contains("rounds"), "{e}");
}

#[test]
fn the_cleanup_table_keeps_rescues_thirty_days_and_sixty_four_megabytes() {
    let c = parse_policy("schema = 0\n[cleanup]\n")
        .unwrap()
        .cleanup
        .unwrap();
    assert_eq!((c.rescue_days, c.rescue_max_mb), (30, 64));
    let c = parse_policy("schema = 0\n[cleanup]\nrescue_days = 7\nrescue_max_mb = 0\n")
        .unwrap()
        .cleanup
        .unwrap();
    assert_eq!((c.rescue_days, c.rescue_max_mb), (7, 0));
    for (bad, key) in [
        ("rescue_days = 0", "cleanup.rescue_days"),
        ("rescue_days = 3651", "cleanup.rescue_days"),
        ("rescue_max_mb = 4097", "cleanup.rescue_max_mb"),
    ] {
        let e = one(parse_policy(&format!("schema = 0\n[cleanup]\n{bad}\n")));
        assert_eq!(e.key.as_deref(), Some(key), "{bad}");
    }
}

#[test]
fn rule_shapes() {
    let ok = |t: &str| parse_rules(&format!("schema = 0\n[[rule]]\n{t}")).map(|_| ());
    assert!(ok("id = \"a\"\nevery = \"8h\"\ndo = { kind = \"session.start\", role = \"routine\", prompt = \"prompts/a.md\" }\n").is_ok());
    assert!(ok(
        "id = \"a\"\nat = \"08:00\"\ndays = [\"mon\"]\nargv = [\"/usr/bin/true\"]\ntimeout_s = 5\n"
    )
    .is_ok());
    assert!(
        ok("id = \"a\"\non = \"signal.*\"\nrate = \"6/h\"\nargv = [\"/usr/bin/true\"]\n").is_ok()
    );
    for (bad, key) in [
        (
            "id = \"a\"\nevery = \"8h\"\non = \"notice.raised\"\nargv = [\"/usr/bin/true\"]\n",
            "rule[0].on",
        ),
        (
            "id = \"a\"\nevery = \"8x\"\nargv = [\"/usr/bin/true\"]\n",
            "rule[0].every",
        ),
        (
            "id = \"a\"\nat = \"25:00\"\ndays = [\"mon\"]\nargv = [\"/usr/bin/true\"]\n",
            "rule[0].at",
        ),
        (
            "id = \"a\"\nevery = \"8h\"\nargv = [\"true\"]\n",
            "rule[0].argv",
        ),
        ("id = \"a\"\nevery = \"8h\"\n", "rule[0].do"),
        (
            "id = \"a\"\non = \"notice.raised\"\nonce = true\nargv = [\"/usr/bin/true\"]\n",
            "rule[0].expires",
        ),
        (
            "id = \"a\"\nevery = \"8h\"\ndo = { kind = \"session.start\", role = \"worker\" }\n",
            "rule[0].do",
        ),
        (
            "id = \"a\"\nevery = \"8h\"\ndo = { kind = \"item.set\" }\n",
            "rule[0].do",
        ),
        (
            "id = \"a\"\non = \"notice.rasied\"\nargv = [\"/usr/bin/true\"]\n",
            "rule[0].on",
        ),
        (
            "id = \"A b\"\nevery = \"8h\"\nargv = [\"/usr/bin/true\"]\n",
            "rule[0].id",
        ),
    ] {
        let e = one(ok(bad));
        assert_eq!(e.key.as_deref(), Some(key), "{bad}: {e}");
    }
    let e = one(ok(
        "id = \"a\"\non = \"notice.rasied\"\nargv = [\"/usr/bin/true\"]\n",
    ));
    assert_eq!(e.suggestion.as_deref(), Some("notice.raised"));
    let e = one(parse_rules(
        "schema = 0\n[[rule]]\nid = \"a\"\nevery = \"1h\"\nargv = [\"/usr/bin/true\"]\n[[rule]]\nid = \"a\"\nevery = \"1h\"\nargv = [\"/usr/bin/true\"]\n",
    ));
    assert!(e.message.contains("twice"), "{e}");
}

#[test]
fn rule_argv_may_not_lie_under_the_roots() {
    use herd_profile::files::validate_rules_with_profile;
    let p = parse_profile(MIN).unwrap();
    let r = parse_rules(
        "schema = 0\n[[rule]]\nid = \"a\"\nevery = \"1h\"\nargv = [\"/home/user/repos/tool\"]\n",
    )
    .unwrap();
    assert_eq!(
        validate_rules_with_profile(&r, &p, std::path::Path::new("/home/user/.herd")).len(),
        1
    );
    let r = parse_rules(
        "schema = 0\n[[rule]]\nid = \"a\"\nevery = \"1h\"\nargv = [\"/home/user/.herd/x\"]\n",
    )
    .unwrap();
    assert_eq!(
        validate_rules_with_profile(&r, &p, std::path::Path::new("/home/user/.herd")).len(),
        1
    );
    let r = parse_rules(
        "schema = 0\n[[rule]]\nid = \"a\"\nevery = \"1h\"\nargv = [\"/usr/local/bin/tool\"]\n",
    )
    .unwrap();
    assert!(
        validate_rules_with_profile(&r, &p, std::path::Path::new("/home/user/.herd")).is_empty()
    );
}

#[test]
fn judge_shapes() {
    // `[judge]` is a program like a command rule's: an argv array with an absolute
    // `argv[0]`, and a timeout of 1 to 600 seconds.
    let ok = |t: &str| parse_rules(&format!("schema = 0\n[judge]\n{t}"));
    let r = ok("argv = [\"/usr/bin/true\", \"-p\"]\n").unwrap();
    let j = r.judge.unwrap();
    assert_eq!(j.argv, ["/usr/bin/true", "-p"]);
    assert_eq!(j.timeout_s, None);
    assert!(ok("argv = [\"/usr/bin/true\"]\ntimeout_s = 600\n").is_ok());
    assert!(parse_rules("schema = 0\n").unwrap().judge.is_none());
    for (bad, key) in [
        ("argv = []\n", "judge.argv"),
        ("argv = [\"claude\", \"-p\"]\n", "judge.argv"),
        ("argv = [\"/usr/bin/true\", \"a\\u0007\"]\n", "judge.argv"),
        (
            "argv = [\"/usr/bin/true\"]\ntimeout_s = 0\n",
            "judge.timeout_s",
        ),
        (
            "argv = [\"/usr/bin/true\"]\ntimeout_s = 601\n",
            "judge.timeout_s",
        ),
    ] {
        let e = one(ok(bad));
        assert_eq!(e.key.as_deref(), Some(key), "{bad}: {e}");
    }
    let e = one(ok(
        "argv = [\"/usr/bin/true\"]\ncommand = [\"/usr/bin/true\"]\n",
    ));
    assert!(e.message.contains("command"), "{e}");
}

#[test]
fn judge_argv_may_not_lie_under_the_roots() {
    use herd_profile::files::validate_rules_with_profile;
    let p = parse_profile(MIN).unwrap();
    let home = std::path::Path::new("/home/user/.herd");
    for (argv0, problems) in [
        ("/home/user/repos/judge", 1),
        ("/home/user/.herd/profile/judge", 1),
        ("/usr/local/bin/judge", 0),
    ] {
        let r = parse_rules(&format!("schema = 0\n[judge]\nargv = [\"{argv0}\"]\n")).unwrap();
        let e = validate_rules_with_profile(&r, &p, home);
        assert_eq!(e.len(), problems, "{argv0}: {e:?}");
        if let Some(e) = e.first() {
            assert_eq!(e.key.as_deref(), Some("judge.argv"));
        }
    }
}

#[test]
fn supervisor_shapes() {
    // `[supervisor]` is a program like the judge's, with a daily budget in dollars and in
    // wakes: a budget of 0 or below would never let it wake, so it is refused.
    let ok = |t: &str| parse_rules(&format!("schema = 0\n[supervisor]\n{t}"));
    let r = ok("argv = [\"/usr/bin/true\", \"-p\"]\n").unwrap();
    let s = r.supervisor.unwrap();
    assert_eq!(s.argv, ["/usr/bin/true", "-p"]);
    assert_eq!((s.timeout(), s.budget(), s.wakes()), (60, 2.0, 40));
    let s = ok("argv = [\"/usr/bin/true\"]\ntimeout_s = 90\nbudget_usd = 0.5\nmax_wakes = 10\n")
        .unwrap()
        .supervisor
        .unwrap();
    assert_eq!((s.timeout(), s.budget(), s.wakes()), (90, 0.5, 10));
    // The fuse on cards an hour, and the signals it wakes on only when named.
    assert_eq!(s.tells(), 6);
    assert!(!s.wakes_on("turn_done") && !s.wakes_on("judge_blocked"));
    let s = ok("argv = [\"/usr/bin/true\"]\nmax_tells_per_hour = 2\nwake_on = [\"turn_done\", \"judge_blocked\"]\n")
        .unwrap()
        .supervisor
        .unwrap();
    assert_eq!(s.tells(), 2);
    assert!(s.wakes_on("turn_done") && s.wakes_on("judge_blocked"));
    assert!(parse_rules("schema = 0\n").unwrap().supervisor.is_none());
    for (bad, key) in [
        ("argv = []\n", "supervisor.argv"),
        ("argv = [\"claude\", \"-p\"]\n", "supervisor.argv"),
        (
            "argv = [\"/usr/bin/true\"]\ntimeout_s = 0\n",
            "supervisor.timeout_s",
        ),
        (
            "argv = [\"/usr/bin/true\"]\nbudget_usd = 0.0\n",
            "supervisor.budget_usd",
        ),
        (
            "argv = [\"/usr/bin/true\"]\nbudget_usd = 1000.0\n",
            "supervisor.budget_usd",
        ),
        (
            "argv = [\"/usr/bin/true\"]\nmax_wakes = 0\n",
            "supervisor.max_wakes",
        ),
        (
            "argv = [\"/usr/bin/true\"]\nmax_tells_per_hour = 0\n",
            "supervisor.max_tells_per_hour",
        ),
        (
            "argv = [\"/usr/bin/true\"]\nmax_tells_per_hour = 61\n",
            "supervisor.max_tells_per_hour",
        ),
        (
            "argv = [\"/usr/bin/true\"]\nwake_on = [\"milestone\"]\n",
            "supervisor.wake_on",
        ),
        (
            "argv = [\"/usr/bin/true\"]\nwake_on = [\"turn_done\", \"turn_done\"]\n",
            "supervisor.wake_on",
        ),
    ] {
        let e = one(ok(bad));
        assert_eq!(e.key.as_deref(), Some(key), "{bad}: {e}");
    }
    let e = one(ok("argv = [\"/usr/bin/true\"]\nmode = \"on_call\"\n"));
    assert!(e.message.contains("mode"), "{e}");
    // Its program may not lie under the roots either (C1).
    use herd_profile::files::validate_rules_with_profile;
    let p = parse_profile(MIN).unwrap();
    let r = parse_rules("schema = 0\n[supervisor]\nargv = [\"/home/user/repos/sup\"]\n").unwrap();
    let e = validate_rules_with_profile(&r, &p, std::path::Path::new("/home/user/.herd"));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].key.as_deref(), Some("supervisor.argv"));
}

#[test]
fn a_sandbox_token_source_names_where_the_token_comes_from_never_the_token() {
    use herd_profile::files::TokenSource;
    let p = parse_profile(&format!(
        "{MIN}[sandbox]\ngh_token = {{ env = \"HERD_GH_TOKEN\" }}\n"
    ))
    .unwrap();
    assert_eq!(
        p.sandbox.gh_token,
        Some(TokenSource::Env("HERD_GH_TOKEN".into()))
    );
    let p = parse_profile(&format!(
        "{MIN}[sandbox]\ngh_token = {{ argv = [\"/usr/bin/security\", \"find-generic-password\", \"-w\"] }}\n"
    ))
    .unwrap();
    assert_eq!(
        p.sandbox.gh_token,
        Some(TokenSource::Argv(vec![
            "/usr/bin/security".into(),
            "find-generic-password".into(),
            "-w".into()
        ]))
    );
    assert_eq!(parse_profile(MIN).unwrap().sandbox.gh_token, None);

    // A token pasted in place of its source is refused, and the error never repeats it.
    let pasted = "ghp_a28PastedByMistake0123456789";
    for bad in [
        format!("\"{pasted}\""),
        format!("{{ value = \"{pasted}\" }}"),
        format!("{{ env = \"X\", argv = [\"/bin/{pasted}\"] }}"),
    ] {
        let e = one(parse_profile(&format!(
            "{MIN}[sandbox]\ngh_token = {bad}\n"
        )));
        assert!(!e.to_string().contains(pasted), "{e}");
        assert!(e.to_string().contains("never the token itself"), "{e}");
    }

    // A variable name, and a program as C1 wants it.
    for (bad, why) in [
        ("{ env = \"GH TOKEN\" }", "a variable name"),
        ("{ argv = [] }", "an empty argv"),
        ("{ argv = [\"bin/token\"] }", "must be absolute"),
        (
            "{ argv = [\"/home/user/repos/tools/token\"] }",
            "under repos_root or worktrees_root",
        ),
    ] {
        let e = one(parse_profile(&format!(
            "{MIN}[sandbox]\ngh_token = {bad}\n"
        )));
        assert_eq!(e.key.as_deref(), Some("sandbox.gh_token"), "{bad}");
        assert!(e.to_string().contains(why), "{bad}: {e}");
    }
}

#[test]
fn a_reviewer_takes_its_harness_by_the_workers_from_allow() {
    let ok = format!(
        "{MIN}[roles.reviewer]\nallow = {{ claude = \"ask\", codex = \"unattended\" }}\n\
         by_worker = {{ claude = \"codex\", codex = \"claude\" }}\n"
    );
    let p = parse_profile(&ok).unwrap();
    let r = p.roles.get(Role::Reviewer);
    assert_eq!(r.by_worker.get("claude").map(String::as_str), Some("codex"));
    assert_eq!(r.by_worker.get("codex").map(String::as_str), Some("claude"));
    // None by default, for every role.
    assert!(parse_profile(MIN)
        .unwrap()
        .roles
        .get(Role::Reviewer)
        .by_worker
        .is_empty());
    // The reviewer's harness must be one the role allows.
    let e = one(parse_profile(&format!(
        "{MIN}[roles.reviewer]\nallow = {{ claude = \"ask\" }}\nby_worker = {{ claude = \"codex\" }}\n"
    )));
    assert_eq!(e.key.as_deref(), Some("roles.reviewer.by_worker"));
    assert!(
        e.message
            .contains("\"codex\" for a worker on claude is not in allow"),
        "{e}"
    );
    // Only the reviewer takes it.
    let e = one(parse_profile(&format!(
        "{MIN}[roles.worker]\nallow = {{ claude = \"reviewed\" }}\nby_worker = {{ claude = \"claude\" }}\n"
    )));
    assert_eq!(e.key.as_deref(), Some("roles.worker.by_worker"));
}

/// Catches an intake that reads issues before the owner names a label (D15), one that has no
/// forge to read them through, and keys out of bounds.
#[test]
fn the_intake_is_off_until_a_label_is_named_and_reads_through_the_forge() {
    let p = parse_profile(MIN).unwrap();
    assert_eq!(p.intake.label, "");
    assert_eq!(
        (p.intake.plan.as_str(), p.intake.kind.as_str()),
        ("issues", "pr")
    );
    assert_eq!(p.intake.poll_s, 120);
    let forge = "[forge]\naccount = \"example-user\"\nowners = [\"example-org\"]\n";
    let with = |intake: &str| parse_profile(&format!("{MIN}{forge}[intake]\n{intake}\n"));
    assert_eq!(with("label = \"herd\"").unwrap().intake.label, "herd");
    let e = one(parse_profile(&format!("{MIN}[intake]\nlabel = \"herd\"\n")));
    assert_eq!(e.key.as_deref(), Some("intake.label"));
    for (bad, key) in [
        ("label = \" herd\"", "intake.label"),
        ("label = \"a\\u0007b\"", "intake.label"),
        ("label = \"a\\\"b\"", "intake.label"),
        ("plan = \"adhoc\"", "intake.plan"),
        ("plan = \"Issues\"", "intake.plan"),
        ("kind = \"merge\"", "intake.kind"),
        ("poll_s = 29", "intake.poll_s"),
        ("poll_s = 3601", "intake.poll_s"),
        ("labellers = [\"@helper\"]", "intake.labellers"),
        ("labellers = [\"a b\"]", "intake.labellers"),
        ("labellers = [\"-helper\"]", "intake.labellers"),
    ] {
        let e = one(with(bad));
        assert_eq!(e.key.as_deref(), Some(key), "{bad}");
    }
    let p = with("label = \"herd\"\nlabellers = [\"Example-Helper\"]").unwrap();
    assert!(p.intake.trusts("example-user", "EXAMPLE-USER"));
    assert!(p.intake.trusts("example-user", "example-helper"));
    assert!(!p.intake.trusts("example-user", "stranger"));
    assert!(!p.intake.trusts("example-user", ""));
    let e = with("label = \"herd\"\nplan = \"linear\"\n[linear]\nteam = \"EX\"")
        .expect_err("one plan for two sources");
    assert!(
        e.iter().any(|e| e.key.as_deref() == Some("intake.plan")),
        "{e:?}"
    );
}
