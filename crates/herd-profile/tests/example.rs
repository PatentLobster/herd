//! `profiles/example/` passes `config check`: every file loads and every template renders
//! against the longest allowed ids, for every role, allowed harness and done rule.

use herd_profile::template::{self, render_contract, render_first_prompt, ContractCtx};
use herd_profile::{ack, check_dir, ActiveProfile};
use herd_protocol::{DoneRule, Role};
use herd_testkit::{example_profile_dir, temp_home, ProfileBuilder};

#[test]
fn the_example_profile_passes_config_check() {
    let th = temp_home();
    let errors = check_dir(&example_profile_dir(), &th.home.root());
    assert!(
        errors.is_empty(),
        "{}",
        errors
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn every_harness_the_example_allows_is_offered_at_its_allowed_mode() {
    // An allow entry is the highest mode; the manifest must offer that mode for the role, or
    // every start refused. Codex offers `unattended` only.
    let th = temp_home();
    ProfileBuilder::example().write(&th.home).unwrap();
    for f in ack::scan(&th.home).unwrap() {
        ack::install_acked(&th.home, &f.rel, &f.ack_hash()).unwrap();
    }
    let a = ActiveProfile::load_acked(&th.home).unwrap();
    let p = a.profile.as_ref().unwrap();
    let mut codex = 0;
    for role in Role::ALL {
        for (h, max) in &p.roles.get(*role).allow {
            let m = a.manifests.get(h).unwrap();
            assert!(
                m.perm_argv(*role, *max).is_some(),
                "{role}: {h} = {max} is not offered (offered: {:?})",
                m.offered_modes(*role)
            );
            if h == "codex" {
                assert_eq!(*max, herd_protocol::PermMode::Unattended, "{role}");
                codex += 1;
            }
        }
    }
    assert!(codex >= 1, "the example shows Codex once");
}

#[test]
fn every_example_file_has_no_errors_in_scan() {
    let th = temp_home();
    ProfileBuilder::example().write(&th.home).unwrap();
    // The builder writes TOML back from parsed tables: still valid.
    for f in ack::scan(&th.home).unwrap() {
        assert!(f.errors.is_empty(), "{}: {:?}", f.rel, f.errors);
    }
}

#[test]
fn every_template_renders_against_the_longest_ids() {
    let th = temp_home();
    ProfileBuilder::example().write(&th.home).unwrap();
    for f in ack::scan(&th.home).unwrap() {
        ack::install_acked(&th.home, &f.rel, &f.ack_hash()).unwrap();
    }
    let a = ActiveProfile::load_acked(&th.home).unwrap();
    let p = a.profile.as_ref().unwrap();
    let mut rendered = 0;
    for role in Role::ALL {
        for harness in p.roles.get(*role).allow.keys() {
            let m = a.manifests.get(harness).unwrap();
            let mut ctx: ContractCtx = template::longest_ctx(*role, harness, p);
            for done in DoneRule::ALL {
                ctx.done_rule = Some(done.as_str().into());
                let c = render_contract(&a.templates, m, p, &ctx)
                    .unwrap_or_else(|e| panic!("{role}/{harness}/{done}: {e}"));
                assert!(c.starts_with("<!-- herd: session=s_"), "{c}");
                assert!(c.contains("Run `herd whoami`"), "{role}");
                assert!(
                    c.contains("Never read or write in the herd home directory."),
                    "{role}"
                );
                rendered += 1;
            }
            if *role != Role::Routine {
                // The contract forbids herd's home, so the prompt names nothing there: the
                // agent runs `herd contract`, which works in every harness and sandbox.
                let cf = th.home.contract_file(&ctx.session);
                let prompt = render_first_prompt(&a.templates, *role, &ctx, &cf).unwrap();
                assert!(
                    prompt.starts_with("Run `herd contract` and follow it. "),
                    "{role}: {prompt}"
                );
                assert!(
                    !prompt.contains(th.home.root().to_str().unwrap()),
                    "{role}/{harness}: the prompt points into herd's home: {prompt}"
                );
                assert!(prompt
                    .trim_end()
                    .ends_with("Run `herd contract` to re-read your rules."));
            }
        }
    }
    assert!(rendered >= 4 * 6, "{rendered}");
    assert!(template::check(&a.templates, &a.manifests, p).is_empty());
}

#[test]
fn config_check_finds_a_broken_profile() {
    let th = temp_home();
    ProfileBuilder::example()
        .template("nudges/ci.txt", "Fix {pr} now, ask @owner")
        .template("contracts/fragments/wait/claude.md", "")
        .write(&th.home)
        .unwrap();
    std::fs::remove_file(
        th.home
            .profile_dir()
            .join("templates/contracts/fragments/wait/codex.md"),
    )
    .unwrap();
    let errors = check_dir(&th.home.profile_dir(), &th.home.root());
    let text: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
    assert!(
        text.iter()
            .any(|e| e.contains("nudges/ci.txt") && e.contains("$word or @word")),
        "{text:?}"
    );
    assert!(
        text.iter()
            .any(|e| e.contains("wait/codex.md") && e.contains("missing")),
        "{text:?}"
    );

    // A role that allows a harness whose manifest does not list it.
    let th = temp_home();
    ProfileBuilder::example()
        .set(
            "profile.toml",
            "roles.planner.allow.codex",
            toml::Value::String("ask".into()),
        )
        .write(&th.home)
        .unwrap();
    let errors = check_dir(&th.home.profile_dir(), &th.home.root());
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("does not list role planner")),
        "{errors:?}"
    );
}

#[test]
fn the_example_judge_is_valid_once_uncommented() {
    // The example ships its judge commented out, like every rule. Uncommented, it must load:
    // a `[judge]` that asks a small model through `claude -p`, with its prompt in the argv,
    // and reports what each call cost as JSON so herd counts it.
    let text = std::fs::read_to_string(example_profile_dir().join("rules.toml")).unwrap();
    let block: String = text
        .lines()
        .skip_while(|l| !l.starts_with("# [judge]"))
        .map_while(|l| l.strip_prefix("# "))
        .map(|l| format!("{l}\n"))
        .collect();
    let r = herd_profile::files::parse_rules(&format!("schema = 0\n{block}"))
        .unwrap_or_else(|e| panic!("{e:?}\n{block}"));
    let j = r.judge.expect("a [judge] in the example's rules.toml");
    assert!(j.argv[0].ends_with("/claude"), "{:?}", j.argv);
    for arg in [
        "-p",
        "--model",
        "claude-haiku-5-5",
        "--output-format",
        "json",
        "--system-prompt",
    ] {
        assert!(j.argv.iter().any(|a| a == arg), "{arg}: {:?}", j.argv);
    }
    let prompt = j.argv.last().unwrap();
    for verdict in ["done", "continue", "needs_user", "blocked"] {
        assert!(
            prompt.contains(&format!("\"{verdict}\"")),
            "{verdict}: {prompt}"
        );
    }
}

#[test]
fn the_example_supervisor_is_valid_once_uncommented() {
    // The example ships its supervisor commented out too. Uncommented, it must load: a
    // `[supervisor]` that asks a small model through `claude -p`, reports its cost as JSON,
    // and names the four decisions in its prompt.
    let text = std::fs::read_to_string(example_profile_dir().join("rules.toml")).unwrap();
    let block: String = text
        .lines()
        .skip_while(|l| !l.starts_with("# [supervisor]"))
        .map_while(|l| l.strip_prefix("# "))
        .map(|l| format!("{l}\n"))
        .collect();
    let r = herd_profile::files::parse_rules(&format!("schema = 0\n{block}"))
        .unwrap_or_else(|e| panic!("{e:?}\n{block}"));
    let s = r
        .supervisor
        .expect("a [supervisor] in the example's rules.toml");
    assert!(s.argv[0].ends_with("/claude"), "{:?}", s.argv);
    for arg in [
        "-p",
        "--model",
        "claude-haiku-5-5",
        "--output-format",
        "json",
    ] {
        assert!(s.argv.iter().any(|a| a == arg), "{arg}: {:?}", s.argv);
    }
    assert_eq!((s.budget(), s.wakes(), s.timeout()), (2.0, 40, 60));
    assert_eq!(s.tells(), 6);
    assert!(s.wake_on.is_empty(), "the extra signals stay commented out");
    let prompt = s.argv.last().unwrap();
    for decision in ["silent", "digest", "tell", "act"] {
        assert!(
            prompt.contains(&format!("\"{decision}\"")),
            "{decision}: {prompt}"
        );
    }
}
