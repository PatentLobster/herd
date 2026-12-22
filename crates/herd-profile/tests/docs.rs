//! The built-in manifests are the blocks of harness.md section 6 verbatim, and every TOML
//! example in the contracts parses with this crate's schemas (so the schemas hold every key
//! the contracts show).

use std::path::PathBuf;

use herd_profile::files::{parse_policy, parse_profile, parse_rules};
use herd_profile::harness::{builtin_text, Manifest};

fn doc(name: &str) -> String {
    let p: PathBuf = herd_testkit::workspace_root()
        .join("docs/reference")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// The ```toml blocks between the heading that starts with `from` and the next `## `.
fn toml_blocks(text: &str, from: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    let mut block: Option<String> = None;
    for line in text.lines() {
        if line.starts_with("## ") {
            in_section = line.starts_with(from);
            continue;
        }
        if !in_section {
            continue;
        }
        match (&mut block, line) {
            (None, "```toml") => block = Some(String::new()),
            (Some(b), "```") => {
                out.push(std::mem::take(b));
                block = None;
            }
            (Some(b), l) => {
                b.push_str(l);
                b.push('\n');
            }
            (None, _) => {}
        }
    }
    out
}

#[test]
fn builtin_manifests_are_harness_md_section_6_verbatim() {
    let blocks = toml_blocks(&doc("harness.md"), "## 6.");
    assert_eq!(blocks.len(), 4, "Claude, Codex, Pi, Cursor");
    for (id, block) in ["claude", "codex", "pi", "cursor"].iter().zip(&blocks) {
        let text = builtin_text(id).unwrap();
        assert_eq!(
            text, block,
            "manifests/{id}.toml differs from harness.md section 6"
        );
        let m = Manifest::parse(id, text).unwrap();
        assert_eq!(&m.id, id);
    }
}

#[test]
fn the_schema_example_of_harness_md_section_2_parses() {
    let blocks = toml_blocks(&doc("harness.md"), "## 2.");
    assert_eq!(blocks.len(), 1);
    let m = Manifest::parse("example", &blocks[0]).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(m.id, "example");
    assert_eq!(m.hooks.on.len(), 2);
    assert!(m.permissions.reviewer.is_some());
}

#[test]
fn the_examples_of_profile_md_parse() {
    let text = doc("profile.md");
    let p = toml_blocks(&text, "## 2.");
    assert_eq!(p.len(), 1);
    let profile = parse_profile(&p[0]).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        profile.watch.herdr_socket, "",
        "herdr_socket defaults to no herdr"
    );
    let pol = toml_blocks(&text, "## 3.");
    assert_eq!(pol.len(), 1);
    let doc_policy = parse_policy(&pol[0]).unwrap_or_else(|e| panic!("{e:?}"));
    // Section 3 shows the example profile's levels: the same kinds at
    // the same levels as profiles/example/policy.toml.
    let example = std::fs::read_to_string(herd_testkit::example_profile_dir().join("policy.toml"))
        .expect("read the example policy");
    let example = parse_policy(&example).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        doc_policy.levels, example.levels,
        "profile.md section 3 and profiles/example/policy.toml differ"
    );
    assert_eq!(
        doc_policy.caps, example.caps,
        "the caps of profile.md section 3 and profiles/example/policy.toml differ"
    );
    assert_eq!(
        doc_policy.local, example.local,
        "the [local] of profile.md section 3 and profiles/example/policy.toml differ"
    );
    assert_eq!(
        example.local.start,
        herd_protocol::Level::Click,
        "a local start is not auto in the example"
    );
    assert_eq!(
        doc_policy
            .caps
            .get(&herd_protocol::CommandKind::SessionWake)
            .map(|c| c.per_session),
        Some(2),
        "session.wake has a cap per session"
    );
    assert_eq!(
        doc_policy
            .levels
            .get(&herd_protocol::CommandKind::SessionStart),
        Some(&herd_protocol::Level::Auto)
    );
    let rules = toml_blocks(&text, "## 6.");
    assert_eq!(rules.len(), 3);
    let r = parse_rules(&rules[0]).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(r.rule.len(), 3);
    // "The judge": its example is a valid `[judge]`.
    let r = parse_rules(&format!("schema = 0\n{}", rules[1])).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(r.judge.is_some_and(|j| j.timeout_s == Some(60)));
    // Section 7: the override that lets herd run later patch releases.
    let o = toml_blocks(&text, "## 7.");
    assert_eq!(o.len(), 1);
    let o = herd_profile::harness::parse_override("harness/claude.override.toml", &o[0])
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        o.probe.and_then(|p| p.newer),
        Some(herd_profile::harness::Newer::Patch)
    );
    // "The supervisor": its example is a valid `[supervisor]`.
    let r = parse_rules(&format!("schema = 0\n{}", rules[2])).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(r
        .supervisor
        .is_some_and(|s| s.budget_usd == Some(2.0) && s.max_wakes == Some(40)));
}
