//! The argv of `agent.start` and of a resume (harness.md section 3), agent names and the
//! value checks of harness.md section 2.

use herd_profile::harness::{agent_name, canonical, ArgvError, Manifest, Manifests, Vars};
use herd_protocol::{PermMode, Role};
use herd_testkit::temp_home;

/// A setter for one field of `Vars`.
type Field = fn(&mut Vars) -> &mut Option<String>;

const UUID: &str = "0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3";
const SID: &str = "s_01JF2Q8Z6T0V9W4K3M7N5P1R2S";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn builtin(id: &str) -> Manifest {
    Manifests::builtin()
        .get(id)
        .cloned()
        .expect("built-in manifest")
}

/// Canonical paths of a fresh home, as herd-exec passes them.
struct Paths {
    _home: herd_testkit::TempHome,
    contract: String,
    integration: String,
    spool: String,
    socket: String,
    git_common: String,
    cwd: String,
}

fn paths(harness: &str) -> Paths {
    let th = temp_home();
    let h = &th.home;
    for d in [
        h.contracts_dir(),
        h.integration_dir(harness),
        h.spool_dir(),
        h.run_dir(),
        h.root().join("repo/.git"),
    ] {
        std::fs::create_dir_all(&d).unwrap();
    }
    std::fs::write(h.contract_file(SID), "x").unwrap();
    std::fs::write(h.socket(), "").unwrap();
    // A symbolic link in the way: canonical() must resolve it (Codex refuses a link).
    let link = h.root().join("cwd-link");
    std::os::unix::fs::symlink(h.root().join("repo"), &link).unwrap();
    Paths {
        contract: canonical(&h.contract_file(SID)).unwrap(),
        integration: canonical(&h.integration_dir(harness)).unwrap(),
        spool: canonical(&h.spool_dir()).unwrap(),
        socket: canonical(&h.socket()).unwrap(),
        git_common: canonical(&h.root().join("repo/.git")).unwrap(),
        cwd: canonical(&link).unwrap(),
        _home: th,
    }
}

fn vars(p: &Paths, name: &str, model: Option<&str>) -> Vars {
    Vars {
        name: Some(name.into()),
        herd_session: Some(SID.into()),
        harness_session: Some(UUID.into()),
        contract_file: Some(p.contract.clone()),
        integration_dir: Some(p.integration.clone()),
        spool_dir: Some(p.spool.clone()),
        socket: Some(p.socket.clone()),
        git_common_dir: Some(p.git_common.clone()),
        cwd: Some(p.cwd.clone()),
        model: model.map(str::to_string),
        ..Vars::default()
    }
}

#[test]
fn canonical_resolves_links() {
    let p = paths("codex");
    assert!(p.cwd.ends_with("/repo"), "{}", p.cwd);
    assert!(!p.cwd.contains("cwd-link"));
}

#[test]
fn claude_worker_reviewed() {
    let p = paths("claude");
    let m = builtin("claude");
    let got = m
        .start_args(Role::Worker, PermMode::Reviewed, &vars(&p, "demo-3b", None))
        .unwrap();
    let want = s(&[
        "--name",
        "demo-3b",
        "--plugin-dir",
        &p.integration,
        "--permission-mode",
        "auto",
        "--append-system-prompt-file",
        &p.contract,
        "--session-id",
        UUID,
    ]);
    assert_eq!(got, want);
    // With a model, model_args come last.
    let got = m
        .start_args(
            Role::Worker,
            PermMode::Reviewed,
            &vars(&p, "demo-3b", Some("opus")),
        )
        .unwrap();
    assert_eq!(&got[got.len() - 2..], &s(&["--model", "opus"])[..]);
}

#[test]
fn claude_planner_ask() {
    let p = paths("claude");
    let got = builtin("claude")
        .start_args(Role::Planner, PermMode::Ask, &vars(&p, "demo-plan", None))
        .unwrap();
    let want = s(&[
        "--name",
        "demo-plan",
        "--plugin-dir",
        &p.integration,
        "--permission-mode",
        "manual",
        "--allowedTools",
        "Bash(herd:*)",
        "--append-system-prompt-file",
        &p.contract,
        "--session-id",
        UUID,
    ]);
    assert_eq!(got, want);
}

#[test]
fn codex_worker_unattended_with_canonical_paths() {
    let p = paths("codex");
    let got = builtin("codex")
        .start_args(
            Role::Worker,
            PermMode::Unattended,
            &vars(&p, "demo-3b", Some("gpt-5.5")),
        )
        .unwrap();
    let cwd = &p.cwd;
    let want = vec![
        "-c".to_string(),
        "check_for_update_on_startup=false".into(),
        "-c".into(),
        format!("projects={{\"{cwd}\"={{trust_level=\"trusted\"}}}}"),
        "-c".into(),
        "developer_instructions=\"Run `herd contract` and follow it.\"".into(),
        "--sandbox".into(),
        "danger-full-access".into(),
        "--ask-for-approval".into(),
        "never".into(),
        "--model".into(),
        "gpt-5.5".into(),
    ];
    assert_eq!(got, want);
    assert!(
        !got.iter().any(|a| a.contains("network_proxy")),
        "herd does not use Codex's network_proxy"
    );
}

#[test]
fn codex_offers_only_unattended_for_every_role_it_lists() {
    // No `ask` or `reviewed` key, so neither mode is
    // offered, and no `[permissions.reviewer]` table: the reviewer runs unattended too.
    let m = builtin("codex");
    assert!(m.permissions.reviewer.is_none());
    let p = paths("codex");
    for role in [Role::Worker, Role::Reviewer, Role::Routine] {
        assert_eq!(m.offered_modes(role), vec![PermMode::Unattended], "{role}");
        assert_eq!(
            m.perm_argv(role, PermMode::Unattended),
            Some(
                &s(&[
                    "--sandbox",
                    "danger-full-access",
                    "--ask-for-approval",
                    "never"
                ])[..]
            ),
            "{role}"
        );
        for perm in [PermMode::Ask, PermMode::Reviewed] {
            assert_eq!(m.perm_argv(role, perm), None, "{role} {perm}");
            assert_eq!(
                m.start_args(role, perm, &vars(&p, "demo-3b", Some("m"))),
                Err(ArgvError::Unavailable { perm, role }),
                "{role} {perm}"
            );
        }
    }
    // Codex does not list planner.
    assert_eq!(
        m.start_args(
            Role::Planner,
            PermMode::Unattended,
            &vars(&p, "demo-plan", Some("m"))
        ),
        Err(ArgvError::RoleNotListed(Role::Planner))
    );
    // Claude and Pi keep their modes.
    assert_eq!(
        builtin("claude").offered_modes(Role::Worker),
        vec![PermMode::Ask, PermMode::Reviewed, PermMode::Unattended]
    );
    assert_eq!(
        builtin("pi").offered_modes(Role::Worker),
        vec![PermMode::Ask, PermMode::Reviewed, PermMode::Unattended]
    );
}

#[test]
fn pi_lists_worker_and_routine_and_its_argv_order_holds() {
    let p = paths("pi");
    let m = builtin("pi");
    let v = Vars {
        harness_session: Some("pi_session-01".into()),
        ..vars(&p, "demo-3b", Some("example/model-1"))
    };
    // Worker and routine first; planner, reviewer and desk stay off.
    for role in [Role::Planner, Role::Reviewer, Role::Desk] {
        assert_eq!(
            m.start_args(role, PermMode::Ask, &v),
            Err(ArgvError::RoleNotListed(role))
        );
    }
    let integ = &p.integration;
    for role in [Role::Worker, Role::Routine] {
        let got = m.start_args(role, PermMode::Ask, &v).unwrap();
        let want = s(&[
            "--name",
            "demo-3b",
            "--no-approve",
            "-e",
            &format!("{integ}/herd.ts"),
            "--herd-gate",
            "ask",
            "--append-system-prompt",
            &p.contract,
            "--session-id",
            "pi_session-01",
            "--model",
            "example/model-1",
        ]);
        assert_eq!(got, want);
    }
    // Each permission mode is one value of the extension's own flag.
    for (perm, gate) in [
        (PermMode::Ask, "ask"),
        (PermMode::Reviewed, "reviewed"),
        (PermMode::Unattended, "off"),
    ] {
        let got = m.start_args(Role::Worker, perm, &v).unwrap();
        let i = got.iter().position(|a| a == "--herd-gate").unwrap();
        assert_eq!(got[i + 1], gate);
        assert_eq!(got.iter().filter(|a| *a == "--herd-gate").count(), 1);
    }
}

#[test]
fn resume_order() {
    // Claude: resume_args last, no preassign_args.
    let p = paths("claude");
    let got = builtin("claude")
        .resume_args(
            Role::Planner,
            PermMode::Ask,
            &vars(&p, "demo-plan", Some("opus")),
        )
        .unwrap();
    let want = s(&[
        "--name",
        "demo-plan",
        "--plugin-dir",
        &p.integration,
        "--permission-mode",
        "manual",
        "--allowedTools",
        "Bash(herd:*)",
        "--append-system-prompt-file",
        &p.contract,
        "--model",
        "opus",
        "--resume",
        UUID,
    ]);
    assert_eq!(got, want);
    assert!(!got.contains(&"--session-id".to_string()));

    // Codex: the permission argv again (it is not kept), `resume <id>` at the end.
    let p = paths("codex");
    let got = builtin("codex")
        .resume_args(
            Role::Worker,
            PermMode::Unattended,
            &vars(&p, "demo-3b", Some("m1")),
        )
        .unwrap();
    let n = got.len();
    assert_eq!(&got[n - 2..], &s(&["resume", UUID])[..]);
    assert_eq!(
        &got[n - 8..n - 2],
        &s(&[
            "--sandbox",
            "danger-full-access",
            "--ask-for-approval",
            "never",
            "--model",
            "m1",
        ])[..]
    );
    assert_eq!(got[0], "-c");
    assert!(!got.contains(&"--session-id".to_string()));

    // Pi: the contract flag on resume too, then --session <path>.
    let p = paths("pi");
    let mut m = builtin("pi");
    m.roles = vec![Role::Worker];
    let v = Vars {
        harness_session_path: Some(format!("{}/sessions/x.jsonl", p.spool)),
        ..vars(&p, "demo-3b", None)
    };
    let got = m.resume_args(Role::Worker, PermMode::Ask, &v).unwrap();
    let n = got.len();
    assert_eq!(got[n - 4], "--append-system-prompt");
    assert_eq!(got[n - 2], "--session");

    // resume_first puts the resume args before everything.
    let mut m = builtin("claude");
    m.session.resume_first = true;
    let p = paths("claude");
    let got = m
        .resume_args(Role::Worker, PermMode::Reviewed, &vars(&p, "demo-3b", None))
        .unwrap();
    assert_eq!(&got[..2], &s(&["--resume", UUID])[..]);
}

#[test]
fn agent_names() {
    let free = |_: &str| false;
    assert_eq!(
        agent_name(Role::Worker, Some("demo"), Some("3b"), None, &free),
        "demo-3b"
    );
    assert_eq!(
        agent_name(Role::Reviewer, Some("demo"), Some("3b"), None, &free),
        "demo-3b-rev"
    );
    assert_eq!(
        agent_name(Role::Planner, Some("demo"), None, None, &free),
        "demo-plan"
    );
    assert_eq!(agent_name(Role::Desk, None, None, None, &free), "desk");
    assert_eq!(
        agent_name(Role::Routine, None, None, Some("dependency-check"), &free),
        "r-dependency-check"
    );
    // Lowercased, other characters replaced.
    assert_eq!(
        agent_name(Role::Worker, Some("demo"), Some("ACME-123.v2"), None, &free),
        "demo-acme-123-v2"
    );
    // Not starting with a letter: an `h` in front.
    assert_eq!(
        agent_name(Role::Worker, Some("2026q4"), Some("a"), None, &free),
        "h2026q4-a"
    );
    // Cut to 32 with a 4-character hash suffix.
    let long = agent_name(
        Role::Worker,
        Some(&"p".repeat(40)),
        Some(&"k".repeat(32)),
        None,
        &free,
    );
    assert_eq!(long.len(), 32, "{long}");
    assert!(long.starts_with(&"p".repeat(27)));
    assert_eq!(&long[27..28], "-");
    assert!(long[28..].bytes().all(|b| b.is_ascii_hexdigit()), "{long}");
    let other = agent_name(
        Role::Worker,
        Some(&"p".repeat(40)),
        Some(&"k".repeat(31)),
        None,
        &free,
    );
    assert_ne!(long, other, "different long names get different hashes");
    // -2, -3 while taken.
    let taken = |n: &str| n == "demo-3b" || n == "demo-3b-2";
    assert_eq!(
        agent_name(Role::Worker, Some("demo"), Some("3b"), None, &taken),
        "demo-3b-3"
    );
    let taken_long = |n: &str| n == long;
    let next = agent_name(
        Role::Worker,
        Some(&"p".repeat(40)),
        Some(&"k".repeat(32)),
        None,
        &taken_long,
    );
    assert_eq!(next.len(), 32);
    assert!(next.ends_with("-2"), "{next}");
    for n in [&long, &next] {
        assert!(herd_profile::harness::is_agent_name(n), "{n}");
    }
}

#[test]
fn values_are_checked_before_substitution() {
    let p = paths("claude");
    let m = builtin("claude");
    let base = vars(&p, "demo-3b", None);
    let bad = |v: Vars| m.start_args(Role::Worker, PermMode::Reviewed, &v);
    let is_bad = |r: Result<Vec<String>, ArgvError>, var: &str| {
        matches!(&r, Err(ArgvError::BadValue { var: v, .. }) if v == var) || panic!("{var}: {r:?}")
    };
    is_bad(
        bad(Vars {
            harness_session: Some("not-a-uuid".into()),
            ..base.clone()
        }),
        "harness_session",
    );
    is_bad(
        bad(Vars {
            model: Some("bad model".into()),
            ..base.clone()
        }),
        "model",
    );
    is_bad(
        bad(Vars {
            model: Some("-x".into()),
            ..base.clone()
        }),
        "model",
    );
    is_bad(
        bad(Vars {
            name: Some("Demo".into()),
            ..base.clone()
        }),
        "name",
    );
    // One row per path variable: '"', '\', a control character, a relative path, a
    // non-canonical path are refused.
    let path_vars: &[(&str, Field)] = &[
        ("contract_file", |v| &mut v.contract_file),
        ("integration_dir", |v| &mut v.integration_dir),
    ];
    for (name, field) in path_vars {
        for value in [
            "/home/user/a\"b",
            "/home/user/a\\b",
            "/home/user/a\nb",
            "relative/path",
            "/home/user/./x",
            "/home/user/../x",
        ] {
            let mut v = base.clone();
            *field(&mut v) = Some(value.to_string());
            is_bad(bad(v), name);
        }
    }
    // Missing variable.
    assert_eq!(
        bad(Vars {
            contract_file: None,
            ..base.clone()
        }),
        Err(ArgvError::MissingVar("contract_file".into()))
    );
    // The sandbox path variables, refused the same way. The built-in Codex manifest no longer
    // uses spool_dir, git_common_dir or socket (it offers unattended only), so a profile manifest
    // that does (an `ask` set of its own) carries them; cwd is the built-in one's.
    let p = paths("codex");
    let text = herd_profile::harness::builtin_text("codex").unwrap().replace(
        "unattended = [",
        "ask = [\"--spool\", \"{spool_dir}\", \"--git\", \"{git_common_dir}\", \"--socket\", \"{socket}\"]\nunattended = [",
    );
    let cx = Manifest::parse("harness/codex.toml", &text).unwrap();
    let base = vars(&p, "demo-3b", Some("m"));
    assert!(cx.start_args(Role::Worker, PermMode::Ask, &base).is_ok());
    let fields: &[(&str, Field)] = &[
        ("cwd", |v| &mut v.cwd),
        ("spool_dir", |v| &mut v.spool_dir),
        ("git_common_dir", |v| &mut v.git_common_dir),
        ("socket", |v| &mut v.socket),
    ];
    for (name, field) in fields {
        let mut v = base.clone();
        *field(&mut v) = Some("/home/user/x\"y".into());
        let r = cx.start_args(Role::Worker, PermMode::Ask, &v);
        assert!(
            matches!(&r, Err(ArgvError::BadValue { var, .. }) if var == name),
            "{name}: {r:?}"
        );
    }
}

#[test]
fn only_lowercase_names_in_braces_are_variables() {
    // Codex's TOML argv holds braces that are not variables; a profile manifest with an
    // unknown {variable} is refused with a suggestion.
    let text = herd_profile::harness::builtin_text("claude")
        .unwrap()
        .replace("\"{integration_dir}\"]", "\"{integraton_dir}\"]");
    let errs = Manifest::parse("harness/claude.toml", &text).unwrap_err();
    assert_eq!(errs[0].key.as_deref(), Some("launch.args"));
    assert_eq!(errs[0].suggestion.as_deref(), Some("integration_dir"));
}

#[test]
fn manifest_accessors() {
    let c = builtin("claude");
    assert_eq!(c.tested_version(), Some("2.1.351"));
    assert_eq!(c.map_perm("default"), Some(PermMode::Ask));
    assert_eq!(c.map_perm("auto"), Some(PermMode::Reviewed));
    assert_eq!(c.map_perm("acceptEdits"), None);
    assert!(c.hook_on("PermissionRequest").is_some());
    assert!(c.allows_role(Role::Planner));
    let ms = Manifests::builtin();
    assert_eq!(
        ms.by_herdr_kind("codex").map(|m| m.id.as_str()),
        Some("codex")
    );
    assert_eq!(ms.get("pi").and_then(|m| m.tested_version()), Some("1.6.1"));
    assert_eq!(
        ms.get("pi").unwrap().roles,
        vec![Role::Worker, Role::Routine],
        "Pi works and runs routines; it does not plan or review"
    );
    assert_eq!(
        ms.get("codex").unwrap().roles,
        vec![Role::Worker, Role::Reviewer, Role::Routine],
        "Codex works, reviews and runs routines; it does not plan"
    );
}

#[test]
fn profile_manifests_replace_override_and_refuse_typos() {
    let th = temp_home();
    let dir = th.home.profile_dir().join("harness");
    std::fs::create_dir_all(&dir).unwrap();
    // A replacement by id, with codex allowed as planner (a profile may want more).
    let codex = herd_profile::harness::builtin_text("codex")
        .unwrap()
        .replace(
            "roles = [\"worker\", \"reviewer\", \"routine\"]",
            "roles = [\"planner\", \"worker\"]",
        );
    std::fs::write(dir.join("codex.toml"), &codex).unwrap();
    std::fs::write(
        dir.join("claude.override.toml"),
        "notes = []\n[probe]\ntested = \"=2.1.400\"\n",
    )
    .unwrap();
    let ms = Manifests::with_dir(&dir).unwrap();
    assert_eq!(
        ms.get("codex").unwrap().roles,
        vec![Role::Planner, Role::Worker]
    );
    assert_eq!(ms.get("claude").unwrap().tested_version(), Some("2.1.400"));
    assert!(ms.get("claude").unwrap().notes.is_empty());
    assert_eq!(ms.get("pi"), Manifests::builtin().get("pi"));

    // An override may set only tested and notes, and only for a built-in.
    std::fs::write(dir.join("claude.override.toml"), "[launch]\nargs = []\n").unwrap();
    let e = Manifests::with_dir(&dir).unwrap_err();
    assert_eq!(e[0].file, "harness/claude.override.toml");
    std::fs::write(dir.join("claude.override.toml"), "notes = []\n").unwrap();
    std::fs::write(dir.join("mine.override.toml"), "notes = []\n").unwrap();
    assert!(Manifests::with_dir(&dir).unwrap_err()[0]
        .message
        .contains("not a built-in"));
    std::fs::remove_file(dir.join("mine.override.toml")).unwrap();

    // The id must be the file name.
    std::fs::write(dir.join("other.toml"), &codex).unwrap();
    assert_eq!(
        Manifests::with_dir(&dir).unwrap_err()[0].key.as_deref(),
        Some("id")
    );
    std::fs::remove_file(dir.join("other.toml")).unwrap();

    // Typos in nested and inline tables name the key and suggest.
    let t = codex.replace("[permissions]", "[permissions.reviwer]");
    let e = &Manifest::parse("harness/codex.toml", &t).unwrap_err()[0];
    assert_eq!(
        (e.key.as_deref(), e.suggestion.as_deref()),
        (Some("permissions.reviwer"), Some("reviewer"))
    );
    let t = codex.replace(
        "exit = { prompt = \"/quit\" }",
        "exit = { promt = \"/quit\" }",
    );
    let e = &Manifest::parse("harness/codex.toml", &t).unwrap_err()[0];
    assert_eq!(
        (e.key.as_deref(), e.suggestion.as_deref()),
        (Some("session.exit.promt"), Some("prompt"))
    );
    let t = codex.replace("prompt = \"type\"", "prompt = \"typ\"");
    let e = &Manifest::parse("harness/codex.toml", &t).unwrap_err()[0];
    assert_eq!(e.suggestion.as_deref(), Some("type"));
    let t = codex.replace("manifest = 0", "manifest = 1");
    assert_eq!(
        Manifest::parse("harness/codex.toml", &t).unwrap_err()[0]
            .key
            .as_deref(),
        Some("manifest")
    );
}

#[test]
fn cursor_start_argv_is_unattended_only_with_the_trust_flag_first() {
    let m = builtin("cursor");
    assert_eq!(m.executable(), "cursor-agent");
    assert_eq!(m.herdr_kind, "cursor");
    let p = paths("cursor");
    let mut v = vars(&p, "demo-3c", Some("composer-2.5"));
    v.harness_session = None;
    let args = m
        .start_args(Role::Worker, PermMode::Unattended, &v)
        .unwrap();
    assert_eq!(
        args,
        s(&[
            "--trust",
            "--force",
            "--sandbox",
            "disabled",
            "--model",
            "composer-2.5"
        ])
    );
    for perm in [PermMode::Ask, PermMode::Reviewed] {
        assert!(matches!(
            m.start_args(Role::Worker, perm, &v),
            Err(ArgvError::Unavailable { .. })
        ));
    }
    for role in [Role::Planner, Role::Desk] {
        assert_eq!(
            m.start_args(role, PermMode::Unattended, &v),
            Err(ArgvError::RoleNotListed(role))
        );
    }
    // A resume passes every argument again, then `--resume <chat id>`.
    v.harness_session = Some(UUID.into());
    let resume = m
        .resume_args(Role::Worker, PermMode::Unattended, &v)
        .unwrap();
    assert_eq!(
        resume,
        s(&[
            "--trust",
            "--force",
            "--sandbox",
            "disabled",
            "--model",
            "composer-2.5",
            "--resume",
            UUID
        ])
    );
    // The board's resume line names the program herdr runs, not the kind.
    assert_eq!(
        m.resume_line(&v).unwrap(),
        s(&["cursor-agent", "--resume", UUID])
    );
}

#[test]
fn the_pane_argv_check_allows_only_the_launchers_own_arguments() {
    let cursor = builtin("cursor");
    let args = s(&["--trust", "--force", "--sandbox", "disabled"]);
    let launched = |pre: &[&str]| {
        let mut a = s(&["/opt/homebrew/bin/cursor-agent"]);
        a.extend(s(pre));
        a.extend(args.clone());
        a
    };
    // as herdr 0.9.5 showed it: the launcher's two arguments, then herd's
    assert!(cursor.argv_matches(
        &launched(&["--use-system-ca", "/x/dist-package/index.js"]),
        &args
    ));
    // without `--use-system-ca` the launcher puts only its script there
    assert!(cursor.argv_matches(&launched(&["/x/dist-package/index.js"]), &args));
    assert!(cursor.argv_matches(&launched(&[]), &args));
    // a third inserted argument, a missing or changed argument of herd's, another program
    assert!(!cursor.argv_matches(
        &launched(&["--use-system-ca", "/x/index.js", "--extra"]),
        &args
    ));
    let mut short = launched(&["/x/index.js"]);
    short.pop();
    assert!(!cursor.argv_matches(&short, &args));
    let mut changed = launched(&["/x/index.js"]);
    *changed.last_mut().unwrap() = "enabled".into();
    assert!(!cursor.argv_matches(&changed, &args));
    let mut other = launched(&[]);
    other[0] = "/usr/bin/cursor".into();
    assert!(!cursor.argv_matches(&other, &args));
    assert!(!cursor.argv_matches(&[], &args));
    // every other built-in manifest compares exactly, with the kind as the program
    for id in ["claude", "codex", "pi"] {
        let m = builtin(id);
        assert_eq!(m.executable(), m.herdr_kind);
        let mut exact = vec![m.herdr_kind.clone()];
        exact.extend(args.clone());
        assert!(m.argv_matches(&exact, &args), "{id}");
        exact.insert(1, "--inserted".into());
        assert!(!m.argv_matches(&exact, &args), "{id}");
    }
}

#[test]
fn probe_executable_and_launcher_args_are_checked() {
    let base = builtin_text_of("cursor");
    for (from, to) in [
        (
            "executable = \"cursor-agent\"",
            "executable = \"/opt/bin/cursor-agent\"",
        ),
        ("executable = \"cursor-agent\"", "executable = \"-x\""),
        ("launcher_args = 2", "launcher_args = 5"),
    ] {
        assert!(base.contains(from));
        let bad = base.replace(from, to);
        let e = Manifest::parse("cursor", &bad).expect_err(to);
        assert!(
            e.iter().any(|e| format!("{e:?}").contains("probe.")),
            "{to}: {e:?}"
        );
    }
}

fn builtin_text_of(id: &str) -> String {
    herd_profile::harness::builtin_text(id).unwrap().to_string()
}
