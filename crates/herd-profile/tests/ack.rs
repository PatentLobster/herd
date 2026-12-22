//! What applies at once and what waits (profile.md section 4): classification, scan,
//! hashes, installing an acknowledged copy.

use std::path::Path;

use herd_profile::ack::{
    classify, classify_with, content_hash, install_acked, is_profile_file, scan, AckRule,
    ChangeClass, ABSENT, ACK_RULE,
};
use herd_profile::files::parse_profile;
use herd_profile::ActiveProfile;
use herd_testkit::temp_home;

fn example(rel: &str) -> String {
    std::fs::read_to_string(herd_testkit::example_profile_dir().join(rel)).unwrap()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), dst).unwrap();
        }
    }
}

#[test]
fn the_switch_waits_for_the_owners_click() {
    assert_eq!(ACK_RULE, AckRule::WaitForClick);
}

#[test]
fn content_hash_is_sha256_hex() {
    assert_eq!(
        content_hash(b"abc"),
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn no_acked_copy_is_guarded_and_same_bytes_unchanged() {
    let p = example("policy.toml");
    assert_eq!(classify("policy.toml", None, &p), ChangeClass::Guarded);
    assert_eq!(
        classify("templates/nudges/ci.txt", None, "x"),
        ChangeClass::Guarded
    );
    assert_eq!(
        classify("policy.toml", Some(&p), &p),
        ChangeClass::Unchanged
    );
}

#[test]
fn policy_levels_lower_tightens_raise_is_guarded() {
    let p = example("policy.toml");
    let lowered = p.replace(
        "\"nudge.ci\"         = \"suggest\"",
        "\"nudge.ci\"         = \"observe\"",
    );
    assert_ne!(lowered, p);
    assert_eq!(
        classify("policy.toml", Some(&p), &lowered),
        ChangeClass::Tighten
    );
    let raised = p.replace(
        "\"nudge.ci\"         = \"suggest\"",
        "\"nudge.ci\"         = \"auto\"",
    );
    assert_eq!(
        classify("policy.toml", Some(&p), &raised),
        ChangeClass::Guarded
    );
    // Removing a line returns the kind to its compiled default: removing nudge.ci's suggest
    // line is no change. Removing session.start's auto line drops it to the
    // compiled click, which tightens.
    let removed = p.replace("\"nudge.ci\"         = \"suggest\"\n", "");
    assert_eq!(
        classify("policy.toml", Some(&p), &removed),
        ChangeClass::Free
    );
    let start = p
        .lines()
        .find(|l| l.starts_with("\"session.start\""))
        .unwrap();
    assert!(start.contains("\"auto\""), "{start}");
    let removed = p.replace(&format!("{start}\n"), "");
    assert_eq!(
        classify("policy.toml", Some(&p), &removed),
        ChangeClass::Tighten
    );
    // A comment-only edit applies at once.
    assert_eq!(
        classify("policy.toml", Some(&p), &format!("{p}\n# note\n")),
        ChangeClass::Free
    );
}

#[test]
fn policy_caps_deny_away() {
    let p = example("policy.toml");
    let c = |live: String| classify("policy.toml", Some(&p), &live);
    assert_eq!(
        c(p.replace("per_session = 3", "per_session = 1")),
        ChangeClass::Tighten
    );
    assert_eq!(
        c(p.replace("per_session = 3", "per_session = 9")),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace("\"nudge.comments\" = { per_session = 3 }\n", "")),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace(
            "repos = [\"example-org/infra\"]",
            "repos = [\"example-org/infra\", \"example-org/prod\"]"
        )),
        ChangeClass::Tighten
    );
    assert_eq!(
        c(p.replace("repos = [\"example-org/infra\"]", "repos = []")),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace("max_hours = 16", "max_hours = 8")),
        ChangeClass::Tighten
    );
    assert_eq!(
        c(p.replace("max_hours = 16", "max_hours = 24")),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace(", \"session.wake\"]", "]")),
        ChangeClass::Tighten
    );
    assert_eq!(
        c(p.replace(
            "new_work = [\"dispatch.next\"]",
            "new_work = [\"dispatch.next\", \"review.start\"]"
        )),
        ChangeClass::Guarded
    );
    // A tightening and a loosening together: guarded.
    let both = p.replace("per_session = 3", "per_session = 1").replace(
        "\"close.done\"       = \"suggest\"",
        "\"close.done\"       = \"auto\"",
    );
    assert_eq!(c(both), ChangeClass::Guarded);
}

#[test]
fn the_retired_hints_table_still_loads_and_the_checker_asks_to_delete_it() {
    use herd_profile::ack::check_edit;
    let p = example("policy.toml");
    let old = format!("{p}\n[hints]\npromote_after = 10\n");
    // An acknowledged copy with the table keeps loading, so herd keeps its policy.
    let loaded = herd_profile::files::parse_policy(&old).unwrap();
    assert!(loaded.retired_hints);
    // The live file is checked: one error on the table's line, saying what replaced it.
    let e = check_edit("policy.toml", old.as_bytes());
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].key.as_deref(), Some("hints"));
    let want = old.lines().position(|l| l == "[hints]").unwrap() as u32 + 1;
    assert_eq!(e[0].line, Some(want), "{e:?}");
    assert!(e[0].message.contains("delete it"), "{e:?}");
    assert!(e[0].message.contains("[grades]"), "{e:?}");
    // Deleting it applies at once and says what it removes.
    assert_eq!(classify("policy.toml", Some(&old), &p), ChangeClass::Free);
    let said = herd_profile::diff::summary("policy.toml", Some(&old), Some(&p));
    assert!(
        said.iter().any(|l| l.contains("removes [hints]")),
        "{said:?}"
    );
}

#[test]
fn profile_free_direction_and_guarded_keys() {
    let p = example("profile.toml");
    let c = |live: String| classify("profile.toml", Some(&p), &live);
    assert_eq!(
        c(p.replace("min_cols = 90", "min_cols = 120")),
        ChangeClass::Free
    );
    assert_eq!(
        c(p.replace("port = 4848", "port = 4850")),
        ChangeClass::Free
    );
    assert_eq!(
        c(p.replace("at = \"08:00\"", "at = \"07:30\"")),
        ChangeClass::Free
    );
    assert_eq!(
        c(p.replace("herdr_poll_ms = 1000", "herdr_poll_ms = 500")),
        ChangeClass::Free
    );
    assert_eq!(
        c(p.replace("poll_quiet_s = 600", "poll_quiet_s = 900")),
        ChangeClass::Free
    );
    assert_eq!(
        c(p.replace(
            "never_mention = [\"@example-review-bot\"]",
            "never_mention = [\"@example-review-bot\", \"@other-bot\"]"
        )),
        ChangeClass::Tighten
    );
    assert_eq!(
        c(p.replace(
            "never_mention = [\"@example-review-bot\"]",
            "never_mention = []"
        )),
        ChangeClass::Guarded
    );
    // Who may hand herd an issue: a new login waits, one taken out holds at once.
    let helper = p.replace("labellers = []", "labellers = [\"helper\"]");
    assert_ne!(helper, p);
    assert_eq!(c(helper.clone()), ChangeClass::Guarded);
    assert_eq!(
        classify("profile.toml", Some(&helper), &p),
        ChangeClass::Tighten
    );
    assert_eq!(
        c(p.replace(
            "allow = { claude = \"reviewed\" }",
            "allow = { claude = \"unattended\" }"
        )),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace(
            "herdr_socket = \"\"",
            "herdr_socket = \"/home/user/h.sock\""
        )),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace("herdr_session = \"default\"", "herdr_session = \"other\"")),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace("file = \"\"", "file = \"/home/user/notes/plans/digest.md\"")),
        ChangeClass::Guarded
    );
    assert_eq!(
        c(p.replace(
            "worker_cwd = \"/home/user/repos\"",
            "worker_cwd = \"/home/user\""
        )),
        ChangeClass::Guarded
    );
    // An invalid live file is guarded (and scan reports its errors).
    assert_eq!(
        c(p.replace("herdr_poll_ms = 1000", "herdr_poll_ms = 10")),
        ChangeClass::Guarded
    );
}

/// `[notices]` is a direction setting: a program that notices go to waits for the owner;
/// taking it out applies at once.
#[test]
fn profile_notices_open_on_a_click_and_close_at_once() {
    let off = example("profile.toml");
    let on = off.replace(
        "argv = []",
        "argv = [\"/usr/local/bin/to-inbox\", \"--quiet\"]",
    );
    assert_ne!(on, off);
    assert!(parse_profile(&on).is_ok());
    let c = |acked: &str, live: &str| classify("profile.toml", Some(acked), live);
    assert_eq!(c(&off, &on), ChangeClass::Guarded, "turning it on waits");
    assert_eq!(c(&on, &off), ChangeClass::Tighten, "turning it off applies");
    let other = on.replace("--quiet", "--loud");
    assert_eq!(
        c(&on, &other),
        ChangeClass::Guarded,
        "another program waits"
    );
    let shorter = on.replace("timeout_s = 10", "timeout_s = 5");
    assert_eq!(c(&on, &shorter), ChangeClass::Tighten);
    assert_eq!(
        c(&shorter, &on),
        ChangeClass::Guarded,
        "a longer timeout waits"
    );
    // C1 at load: an absolute path outside the repositories, a timeout in its bounds.
    assert!(parse_profile(&on.replace("/usr/local/bin/to-inbox", "to-inbox")).is_err());
    assert!(parse_profile(&on.replace("/usr/local/bin/to-inbox", "/home/user/repos/x")).is_err());
    assert!(parse_profile(&on.replace("timeout_s = 10", "timeout_s = 0")).is_err());
    assert!(parse_profile(&on.replace("timeout_s = 10", "timeout_s = 61")).is_err());
}

/// `[phone]` is gone from herd. A profile that still has it, whatever it holds, loads and
/// may be acknowledged: herd ignores the table. The check warns (the change's summary and
/// `scan`'s warnings), never errors, and taking the table out, or adding it, applies at once.
#[test]
fn the_retired_phone_table_still_loads_and_the_check_warns_to_delete_it() {
    use herd_profile::ack::{check_edit, file_warnings};
    let p = example("profile.toml");
    assert!(!p.contains("[phone]"), "the example has no [phone]");
    let old = format!(
        "{p}\n[phone]\nserver = \"https://ntfy.example.org\"\ntopic = \"herd-cards-0123\"\n\
         listen = \"100.101.102.103:4850\"\nhere_minutes = 5\ncard_minutes = 60\n\
         full_text = true\n"
    );
    let loaded = parse_profile(&old).expect("a profile with [phone] still loads");
    assert!(loaded.retired_phone);
    assert!(!parse_profile(&p).unwrap().retired_phone);
    // No error: the copy may be acknowledged as it is.
    assert!(check_edit("profile.toml", old.as_bytes()).is_empty());
    // One warning, on the table, that says to delete it and where notices go now.
    let w = file_warnings("profile.toml", old.as_bytes());
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].key.as_deref(), Some("phone"));
    assert!(w[0].message.contains("delete the table"), "{w:?}");
    assert!(w[0].message.contains("[notices]"), "{w:?}");
    assert!(file_warnings("profile.toml", p.as_bytes()).is_empty());
    // The change's summary says it too, as a warning line.
    let said = herd_profile::diff::summary("profile.toml", Some(&p), Some(&old));
    assert!(
        said.iter()
            .any(|l| l.starts_with("warning: herd no longer has [phone]")),
        "{said:?}"
    );
    // herd ignores the table either way, so neither direction waits.
    let c = |acked: &str, live: &str| classify("profile.toml", Some(acked), live);
    assert_eq!(
        c(&old, &p),
        ChangeClass::Free,
        "deleting it applies at once"
    );
    assert_eq!(
        c(&p, &old),
        ChangeClass::Free,
        "it changes nothing herd does"
    );
}

#[test]
fn every_other_file_is_guarded_when_changed() {
    for rel in [
        "rules.toml",
        "templates/nudges/ci.txt",
        "harness/claude.toml",
        "templates/contracts/worker.md",
    ] {
        assert_eq!(classify(rel, Some("a"), "b"), ChangeClass::Guarded, "{rel}");
        assert_eq!(
            classify_with(AckRule::RulesOnly, rel, Some("a"), "b"),
            if rel == "rules.toml" {
                ChangeClass::Guarded
            } else {
                ChangeClass::Free
            },
            "{rel}"
        );
    }
    assert_eq!(
        classify_with(AckRule::RulesOnly, "policy.toml", None, "x"),
        ChangeClass::Guarded
    );
}

#[test]
fn profile_file_names() {
    for ok in [
        "profile.toml",
        "policy.toml",
        "rules.toml",
        "templates/nudges/ci.txt",
        "harness/claude.toml",
        "harness/claude.override.toml",
    ] {
        assert!(is_profile_file(ok), "{ok}");
    }
    for bad in [
        "../profile.toml",
        "/etc/passwd",
        "templates/../policy.toml",
        "harness/x/y.toml",
        "harness/a.txt",
        "notes.md",
        "templates/.hidden",
        "",
        "templates//x",
    ] {
        assert!(!is_profile_file(bad), "{bad}");
    }
}

#[test]
fn scan_lists_every_file_sorted_and_install_acknowledges_them() {
    let th = temp_home();
    let home = &th.home;
    copy_dir(&herd_testkit::example_profile_dir(), &home.profile_dir());
    std::fs::create_dir_all(home.profile_dir().join("harness")).unwrap();
    std::fs::write(
        home.profile_dir().join("harness/claude.override.toml"),
        "notes = [\"x\"]\n",
    )
    .unwrap();
    std::fs::write(home.profile_dir().join("templates/.swap"), "ignored").unwrap();

    let first = scan(home).unwrap();
    let rels: Vec<&str> = first.iter().map(|f| f.rel.as_str()).collect();
    let mut sorted = rels.clone();
    sorted.sort();
    assert_eq!(rels, sorted, "a stable sorted order for the one first ack");
    assert!(rels.contains(&"profile.toml") && rels.contains(&"templates/contracts/worker.md"));
    assert!(rels.contains(&"harness/claude.override.toml"));
    assert!(!rels.iter().any(|r| r.contains(".swap")));
    assert!(first
        .iter()
        .all(|f| f.class == ChangeClass::Guarded && f.acked_hash.is_none()));
    assert!(
        first.iter().all(|f| f.errors.is_empty()),
        "{:?}",
        first
            .iter()
            .filter(|f| !f.errors.is_empty())
            .collect::<Vec<_>>()
    );

    // Before any acknowledgement: compiled defaults only.
    assert!(ActiveProfile::load_acked(home).is_err());
    assert_eq!(ActiveProfile::live_name(home).as_deref(), Some("example"));

    // One acknowledgement of every file.
    for f in &first {
        install_acked(home, &f.rel, &f.ack_hash()).unwrap();
    }
    let after = scan(home).unwrap();
    assert!(
        after.iter().all(|f| f.class == ChangeClass::Unchanged),
        "{after:?}"
    );
    let active = ActiveProfile::load_acked(home).unwrap();
    assert!(active.acked);
    assert_eq!(active.name, "example");
    assert_eq!(
        active.manifests.get("claude").unwrap().notes,
        vec!["x".to_string()]
    );
    assert!(active.templates.get("nudges/pointer.txt").is_some());

    // A later change: a lowered level tightens, a template edit is guarded, a removal is
    // guarded and acknowledged with ABSENT.
    let pol = home.profile_dir().join("policy.toml");
    let text = std::fs::read_to_string(&pol).unwrap();
    std::fs::write(
        &pol,
        text.replace(
            "\"nudge.ci\"         = \"suggest\"",
            "\"nudge.ci\"         = \"off\"",
        ),
    )
    .unwrap();
    std::fs::write(
        home.profile_dir().join("templates/nudges/ci.txt"),
        "CI is red on {pr}. Fix it.\n",
    )
    .unwrap();
    std::fs::remove_file(home.profile_dir().join("templates/nudges/report.txt")).unwrap();
    let changed = scan(home).unwrap();
    let class = |rel: &str| changed.iter().find(|f| f.rel == rel).unwrap().clone();
    assert_eq!(class("policy.toml").class, ChangeClass::Tighten);
    assert_eq!(class("templates/nudges/ci.txt").class, ChangeClass::Guarded);
    let gone = class("templates/nudges/report.txt");
    assert_eq!(
        (gone.class, gone.live_hash.clone()),
        (ChangeClass::Guarded, None)
    );
    assert_eq!(gone.ack_hash(), ABSENT);

    // A hash that no longer matches the live file is refused and nothing is installed.
    let ci = class("templates/nudges/ci.txt");
    let stale = ci.acked_hash.clone().unwrap();
    let err = install_acked(home, &ci.rel, &stale).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("templates/nudges/ci.txt")).unwrap(),
        example("templates/nudges/ci.txt")
    );
    // A staged copy that is dropped (the transaction recording the ack failed) leaves the
    // acknowledged copy as it was; a committed one replaces it.
    let staged =
        herd_profile::ack::stage_acked(home, &ci.rel, ci.live_hash.as_deref().unwrap()).unwrap();
    drop(staged);
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("templates/nudges/ci.txt")).unwrap(),
        example("templates/nudges/ci.txt")
    );
    let staged = herd_profile::ack::stage_acked(home, &gone.rel, ABSENT).unwrap();
    drop(staged);
    assert!(home
        .acked_dir()
        .join("templates/nudges/report.txt")
        .exists());
    herd_profile::ack::stage_acked(home, &ci.rel, ci.live_hash.as_deref().unwrap())
        .unwrap()
        .commit()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("templates/nudges/ci.txt")).unwrap(),
        "CI is red on {pr}. Fix it.\n"
    );
    install_acked(home, &gone.rel, ABSENT).unwrap();
    assert!(!home
        .acked_dir()
        .join("templates/nudges/report.txt")
        .exists());
    // A path outside the profile is refused.
    let err = install_acked(home, "../state/herd.db", "sha256:00").unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    // No temporary files are left in state/acked/.
    let leftovers: Vec<_> = std::fs::read_dir(home.acked_dir().join("templates/nudges"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn scan_reports_validation_errors() {
    let th = temp_home();
    let home = &th.home;
    copy_dir(&herd_testkit::example_profile_dir(), &home.profile_dir());
    std::fs::write(
        home.profile_dir().join("policy.toml"),
        "schema = 0\n[levles]\n",
    )
    .unwrap();
    std::fs::write(
        home.profile_dir().join("templates/nudges/ci.txt"),
        "Fix {pr} for {owner}\n",
    )
    .unwrap();
    std::fs::write(
        home.profile_dir().join("templates/nudges/pointer.txt"),
        "line one\nline two\n",
    )
    .unwrap();
    let s = scan(home).unwrap();
    let errs = |rel: &str| s.iter().find(|f| f.rel == rel).unwrap().errors.clone();
    assert_eq!(errs("policy.toml")[0].suggestion.as_deref(), Some("levels"));
    assert!(errs("templates/nudges/ci.txt")[0]
        .message
        .contains("{owner}"));
    assert!(errs("templates/nudges/pointer.txt")[0]
        .message
        .contains("one line"));
    assert!(errs("profile.toml").is_empty());
}

// -------------------------------------------------------------- the owner's edited copies

#[test]
fn an_edited_copy_is_checked_as_the_file_is_loaded_with_the_line_of_each_problem() {
    use herd_profile::ack::{check_edit, EDIT_MAX};
    let policy = example("policy.toml");
    assert!(check_edit("policy.toml", policy.as_bytes()).is_empty());
    // A TOML syntax error: the parser's line.
    let lines: Vec<&str> = policy.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("\"nudge.ci\""))
        .unwrap();
    let broken = policy.replace(lines[at], "\"nudge.ci\" = \"click");
    let e = check_edit("policy.toml", broken.as_bytes());
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].file, "policy.toml");
    assert_eq!(e[0].line, Some(at as u32 + 1), "{e:?}");
    // An unknown key (schema): the parser's line, with a suggestion.
    let typo = policy.replace("max_hours = 16", "max_houres = 16");
    let e = check_edit("policy.toml", typo.as_bytes());
    let want = policy
        .lines()
        .position(|l| l.starts_with("max_hours"))
        .unwrap() as u32
        + 1;
    assert_eq!(e[0].line, Some(want), "{e:?}");
    assert_eq!(e[0].suggestion.as_deref(), Some("max_hours"));
    // A validation error after parsing: the line of the key it names.
    let bad = policy.replace(
        "[caps]\n",
        "[caps]\n\"policy.pause\" = { per_session = 1 }\n",
    );
    let e = check_edit("policy.toml", bad.as_bytes());
    let want = bad
        .lines()
        .position(|l| l.starts_with("\"policy.pause\""))
        .unwrap() as u32
        + 1;
    assert_eq!(e[0].line, Some(want), "{e:?}");
    // Templates: UTF-8, known variables (with the line), the size limit.
    let e = check_edit("templates/nudges/ci.txt", b"\xff\xfe");
    assert_eq!(e[0].message, "not UTF-8");
    let e = check_edit(
        "templates/nudges/ci.txt",
        b"CI failed on {pr}.\nSee {secret}\n",
    );
    assert_eq!(e[0].line, Some(2), "{e:?}");
    assert!(e[0].message.contains("{secret}"), "{e:?}");
    assert!(check_edit("templates/nudges/ci.txt", b"CI failed on {pr}.\n").is_empty());
    let big = vec![b'a'; EDIT_MAX + 1];
    assert!(check_edit("templates/primer.md", &big)[0]
        .message
        .contains("larger than 256 KiB"));
    assert!(!check_edit("../x.toml", b"").is_empty());
}

#[test]
fn the_owners_copy_goes_over_the_live_file_only_while_it_is_the_one_edited() {
    use herd_profile::ack::{keep_agent_version, stage_acked_content, stage_live};
    let h = temp_home();
    let home = &h.home;
    std::fs::create_dir_all(home.profile_dir()).unwrap();
    let live = home.profile_dir().join("policy.toml");
    std::fs::write(&live, "agent\n").unwrap();
    let agent = content_hash(b"agent\n");
    // A stale base is refused before anything is staged.
    assert!(stage_live(home, "policy.toml", b"owner\n", &content_hash(b"older\n")).is_err());
    assert!(stage_live(home, "../policy.toml", b"owner\n", &agent).is_err());
    // Staged, then put in place: the live file is the owner's.
    let s = stage_live(home, "policy.toml", b"owner\n", &agent).unwrap();
    assert_eq!(
        std::fs::read_to_string(&live).unwrap(),
        "agent\n",
        "nothing in place before commit"
    );
    assert!(s.commit().unwrap());
    assert_eq!(std::fs::read_to_string(&live).unwrap(), "owner\n");
    // An agent writes again after staging: the later write stays, nothing is overwritten.
    let owner = content_hash(b"owner\n");
    let s = stage_live(home, "policy.toml", b"owner two\n", &owner).unwrap();
    std::fs::write(&live, "agent again\n").unwrap();
    assert!(!s.commit().unwrap());
    assert_eq!(std::fs::read_to_string(&live).unwrap(), "agent again\n");
    let leftovers: Vec<_> = std::fs::read_dir(home.profile_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    // The acknowledged copy is staged from the owner's bytes; the agent's version is kept
    // once, by its hash.
    stage_acked_content(home, "policy.toml", b"owner\n")
        .unwrap()
        .commit()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("policy.toml")).unwrap(),
        "owner\n"
    );
    let kept = keep_agent_version(home, b"agent\n").unwrap();
    assert_eq!(
        kept,
        format!(
            "state/agent-versions/{}",
            agent.trim_start_matches("sha256:")
        )
    );
    assert_eq!(keep_agent_version(home, b"agent\n").unwrap(), kept);
    assert_eq!(std::fs::read(home.root().join(&kept)).unwrap(), b"agent\n");
}

/// The files in `dir` whose names start with `prefix` and end with `suffix`.
fn named(dir: &Path, prefix: &str, suffix: &str) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(prefix) && n.ends_with(suffix)
        })
        .map(|e| e.path())
        .collect()
}

#[cfg(unix)]
fn mode_of(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn a_link_planted_at_a_temporary_name_is_never_followed() {
    use herd_profile::ack::{keep_agent_version, stage_acked_content, stage_live};
    use std::os::unix::fs::{symlink, PermissionsExt};
    let h = temp_home();
    let home = &h.home;
    std::fs::create_dir_all(home.profile_dir()).unwrap();
    std::fs::create_dir_all(home.acked_dir()).unwrap();
    std::fs::create_dir_all(home.agent_versions_dir()).unwrap();
    let live = home.profile_dir().join("policy.toml");
    std::fs::write(&live, "agent\n").unwrap();
    std::fs::set_permissions(&live, std::fs::Permissions::from_mode(0o644)).unwrap();
    let victim = home.root().join("victim");
    std::fs::write(&victim, "victim\n").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();
    // An agent plants links at every name herd used to pick (the pid is easy to see).
    let pid = std::process::id();
    let agent = content_hash(b"agent\n");
    let hex = content_hash(b"agent\n");
    let hex = hex.trim_start_matches("sha256:");
    for planted in [
        home.profile_dir()
            .join(format!(".policy.toml.{pid}.edit.tmp")),
        home.acked_dir().join(format!(".policy.toml.{pid}.tmp")),
        home.agent_versions_dir().join(format!(".{hex}.{pid}.tmp")),
    ] {
        symlink(&victim, &planted).unwrap();
    }
    keep_agent_version(home, b"agent\n").unwrap();
    stage_acked_content(home, "policy.toml", b"owner\n")
        .unwrap()
        .commit()
        .unwrap();
    assert!(stage_live(home, "policy.toml", b"owner\n", &agent)
        .unwrap()
        .commit()
        .unwrap());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "victim\n");
    assert_eq!(mode_of(&victim), 0o600);
    let m = std::fs::symlink_metadata(&live).unwrap();
    assert!(m.file_type().is_file(), "the live file is no link");
    assert_eq!(std::fs::read_to_string(&live).unwrap(), "owner\n");
    assert_eq!(mode_of(&live), 0o644, "the live file keeps its mode");
    let acked = std::fs::symlink_metadata(home.acked_dir().join("policy.toml")).unwrap();
    assert!(acked.file_type().is_file());
}

#[cfg(unix)]
#[test]
fn a_temporary_file_replaced_by_a_link_after_staging_is_refused() {
    use herd_profile::ack::{stage_acked_content, stage_live};
    use std::os::unix::fs::symlink;
    let h = temp_home();
    let home = &h.home;
    std::fs::create_dir_all(home.profile_dir()).unwrap();
    let live = home.profile_dir().join("policy.toml");
    std::fs::write(&live, "agent\n").unwrap();
    let agent = content_hash(b"agent\n");
    let victim = home.acked_dir().join("policy.toml");
    std::fs::create_dir_all(home.acked_dir()).unwrap();
    std::fs::write(&victim, "acked\n").unwrap();
    // The live copy: an agent swaps the staged file for a link into state/acked/.
    let s = stage_live(home, "policy.toml", b"owner\n", &agent).unwrap();
    let tmps = named(&home.profile_dir(), ".policy.toml.edit.", ".tmp");
    assert_eq!(tmps.len(), 1, "{tmps:?}");
    std::fs::remove_file(&tmps[0]).unwrap();
    symlink(&victim, &tmps[0]).unwrap();
    assert!(s.commit().is_err());
    let m = std::fs::symlink_metadata(&live).unwrap();
    assert!(
        m.file_type().is_file(),
        "the live file never becomes a link"
    );
    assert_eq!(std::fs::read_to_string(&live).unwrap(), "agent\n");
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "acked\n");
    // The acknowledged copy: the same swap is refused.
    let s = stage_acked_content(home, "policy.toml", b"owner\n").unwrap();
    let tmps = named(&home.acked_dir(), ".policy.toml.", ".tmp");
    assert_eq!(tmps.len(), 1, "{tmps:?}");
    std::fs::remove_file(&tmps[0]).unwrap();
    symlink(&live, &tmps[0]).unwrap();
    assert!(s.commit().is_err());
    let m = std::fs::symlink_metadata(&victim).unwrap();
    assert!(
        m.file_type().is_file(),
        "the acknowledged copy never becomes a link"
    );
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "acked\n");
    assert!(named(&home.profile_dir(), ".", ".tmp").is_empty());
    assert!(named(&home.acked_dir(), ".", ".tmp").is_empty());
}

#[test]
fn an_agent_write_racing_the_owners_commit_is_never_lost() {
    use herd_profile::ack::stage_live;
    let h = temp_home();
    let home = &h.home;
    std::fs::create_dir_all(home.profile_dir()).unwrap();
    let live = home.profile_dir().join("policy.toml");
    for i in 0..400u32 {
        std::fs::write(&live, "agent\n").unwrap();
        let s = stage_live(home, "policy.toml", b"owner\n", &content_hash(b"agent\n")).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let b2 = barrier.clone();
        let dir = home.profile_dir();
        let later = format!("agent {i}\n");
        let want = later.clone();
        // The agent writes its next version by temporary file and rename, at a varying moment.
        let t = std::thread::spawn(move || {
            let tmp = dir.join("agent-write");
            std::fs::write(&tmp, later).unwrap();
            b2.wait();
            for _ in 0..(i * 97 % 4000) {
                std::hint::spin_loop();
            }
            std::fs::rename(&tmp, dir.join("policy.toml")).unwrap();
        });
        barrier.wait();
        // Either outcome is right: the owner's copy may land before the agent's write or not.
        s.commit().unwrap();
        t.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(&live).unwrap(),
            want,
            "try {i}: the agent's later write was lost"
        );
    }
    let leftovers: Vec<_> = named(&home.profile_dir(), ".", "")
        .into_iter()
        .chain(named(&home.profile_dir(), "agent", ""))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn an_edit_that_breaks_the_checks_across_files_is_told_before_it_is_acknowledged() {
    use herd_profile::check_acked_with;
    let h = temp_home();
    let home = &h.home;
    copy_dir(&herd_testkit::example_profile_dir(), &home.acked_dir());
    assert!(check_acked_with(home, &[]).unwrap().is_empty());
    let profile = example("profile.toml");
    let edited = profile.replace(
        "allow = { claude = \"ask\", codex = \"unattended\" }",
        "allow = { claude = \"ask\", codex = \"unattended\", nosuch = \"ask\" }",
    );
    assert_ne!(edited, profile);
    assert!(herd_profile::ack::check_edit("profile.toml", edited.as_bytes()).is_empty());
    let e = check_acked_with(home, &[("profile.toml".into(), edited.into_bytes())]).unwrap();
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].file, "profile.toml");
    assert!(e[0].message.contains("nosuch"), "{e:?}");
    // Nothing is left behind and state/acked/ is as it was.
    assert_eq!(
        std::fs::read_to_string(home.acked_dir().join("profile.toml")).unwrap(),
        profile
    );
    let left = named(&home.state_dir(), ".check", "");
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn local_start_to_auto_waits_for_the_owner_and_back_to_click_applies_at_once() {
    // Lifting the `click` cap on a local caller's start is a loosening, so it waits for the
    // owner's approve in the web app; putting it back is a tightening and applies at once.
    let p = example("policy.toml");
    let click = "start = \"click\"";
    assert!(p.contains(click), "the example shows the key, off");
    let on = p.replace(click, "start = \"auto\"");
    assert_ne!(on, p);
    assert_eq!(classify("policy.toml", Some(&p), &on), ChangeClass::Guarded);
    assert_eq!(classify("policy.toml", Some(&on), &p), ChangeClass::Tighten);
    // Without the key the cap is the compiled click: removing `auto` tightens, removing
    // `click` changes nothing.
    let line = p.lines().find(|l| l.starts_with(click)).unwrap();
    let gone = p.replace(&format!("{line}\n"), "");
    assert!(!gone.contains("start ="), "{gone}");
    assert_eq!(
        classify("policy.toml", Some(&on), &gone),
        ChangeClass::Tighten
    );
    assert_eq!(classify("policy.toml", Some(&p), &gone), ChangeClass::Free);
    // A file that turns it on with nothing acknowledged before is guarded like any new file.
    assert_eq!(classify("policy.toml", None, &on), ChangeClass::Guarded);
    // The owner's review says what the change does.
    let s = herd_profile::diff::summary("policy.toml", Some(&p), Some(&on));
    assert!(
        s.iter()
            .any(|x| x.starts_with("raises local.start from click to auto")),
        "{s:?}"
    );
    let s = herd_profile::diff::summary("policy.toml", Some(&on), Some(&p));
    assert!(
        s.iter()
            .any(|x| x.starts_with("lowers local.start from auto to click")),
        "{s:?}"
    );
}

#[test]
fn the_dispatch_table_waits_for_the_owner_and_taking_it_out_holds_at_once() {
    // `[dispatch]` is what lets herdd file `dispatch.next`. Adding the table loosens and
    // waits for the owner's approve in the web app; taking it out tightens and applies at
    // once. The mistake this catches: a table that was free to add, so that any process
    // that can write the profile could switch dispatch on.
    let p = example("policy.toml");
    assert!(
        !p.lines().any(|l| l.trim_start().starts_with("[dispatch]")),
        "the example leaves the table commented out"
    );
    let with = |n: u32, per: u32| {
        format!("{p}\n[dispatch]\nmax_workers = {n}\nmax_workers_per_plan = {per}\n")
    };
    let bare = format!("{p}\n[dispatch]\n");
    let c = |a: &str, l: &str| classify("policy.toml", Some(a), l);
    assert_eq!(c(&p, &bare), ChangeClass::Guarded, "the table is new");
    assert_eq!(c(&p, &with(1, 1)), ChangeClass::Guarded, "new, with limits");
    assert_eq!(c(&bare, &p), ChangeClass::Tighten, "the table is gone");
    assert_eq!(
        c(&with(2, 0), &p),
        ChangeClass::Tighten,
        "gone, with its limit"
    );
    assert_eq!(
        c(&bare, &with(0, 0)),
        ChangeClass::Free,
        "the same table, written out"
    );
    // Taking the table out while loosening something else still waits.
    let raised = p.replace(
        "\"dispatch.next\"    = \"suggest\"",
        "\"dispatch.next\"    = \"auto\"",
    );
    assert_ne!(raised, p);
    assert_eq!(c(&bare, &raised), ChangeClass::Guarded);
    // The owner's review says what the change does.
    let summary = |a: &str, l: &str| herd_profile::diff::summary("policy.toml", Some(a), Some(l));
    let s = summary(&p, &with(2, 0));
    assert!(
        s.iter().any(|x| x
            == "adds [dispatch]: herd files dispatch.next for each item that becomes ready, \
                at that kind's level, and may start items by itself, at most 2 workers at once"),
        "{s:?}"
    );
    let s = summary(&p, &bare);
    assert!(
        s.iter().any(|x| x
            == "adds [dispatch] without max_workers: herd files a dispatch.next card for each \
                item that becomes ready and starts none by itself"),
        "{s:?}"
    );
    let s = summary(&p, &with(0, 1));
    assert!(
        s.iter().any(|x| x
            == "adds [dispatch] without max_workers: herd files a dispatch.next card for each \
                item that becomes ready and starts none by itself, at most 1 worker at once \
                in one plan"),
        "{s:?}"
    );
    let s = summary(&with(2, 0), &p);
    assert!(
        s.iter().any(|x| x
            == "removes [dispatch]: herd files no dispatch.next, and withdraws the ones that \
                wait"),
        "{s:?}"
    );
}

/// `[cleanup]` is what lets herdd close finished sessions and remove their worktrees. The
/// mistake this catches: a table that was free to add, so that any process that can write the
/// profile could have herd close panes and remove worktrees.
#[test]
fn the_cleanup_table_waits_for_the_owner_and_taking_it_out_holds_at_once() {
    let p = example("policy.toml");
    assert!(
        !p.lines().any(|l| l.trim_start().starts_with("[cleanup]")),
        "the example leaves the table commented out"
    );
    let with = format!("{p}\n[cleanup]\n");
    let c = |a: &str, l: &str| classify("policy.toml", Some(a), l);
    assert_eq!(c(&p, &with), ChangeClass::Guarded, "the table is new");
    assert_eq!(c(&with, &p), ChangeClass::Tighten, "the table is gone");
    assert!(
        herd_profile::files::parse_policy(&format!("{p}\n[cleanup]\nevery = 1\n")).is_err(),
        "the table has no keys"
    );
    let summary = |a: &str, l: &str| herd_profile::diff::summary("policy.toml", Some(a), Some(l));
    let s = summary(&p, &with);
    assert!(
        s.iter()
            .any(|x| x.starts_with("adds [cleanup]: herd files close.done")),
        "{s:?}"
    );
    let s = summary(&with, &p);
    assert!(
        s.iter().any(|x| x.starts_with("removes [cleanup]")),
        "{s:?}"
    );
}

/// A rescue is how the owner gets a removed worktree back. The mistake this catches: fewer
/// `rescue_days` or `rescue_max_mb` installed at once, so any process that can write the
/// profile could have the next cleanup pass drop every rescue.
#[test]
fn keeping_rescues_for_less_waits_for_the_owner_and_keeping_more_applies_at_once() {
    let p = example("policy.toml");
    let with = |days: u32, mb: u32| {
        format!("{p}\n[cleanup]\nrescue_days = {days}\nrescue_max_mb = {mb}\n")
    };
    let c = |a: &str, l: &str| classify("policy.toml", Some(a), l);
    assert_eq!(
        c(&with(30, 64), &with(1, 64)),
        ChangeClass::Guarded,
        "fewer days"
    );
    assert_eq!(
        c(&with(30, 64), &with(30, 0)),
        ChangeClass::Guarded,
        "fewer megabytes"
    );
    assert_eq!(
        c(&with(30, 64), &with(60, 64)),
        ChangeClass::Tighten,
        "more days"
    );
    assert_eq!(
        c(&with(30, 64), &with(30, 128)),
        ChangeClass::Tighten,
        "more megabytes"
    );
    assert_eq!(
        c(&with(30, 64), &with(60, 0)),
        ChangeClass::Guarded,
        "one less is enough"
    );
}

#[test]
fn the_reviews_table_waits_for_the_owner_and_taking_it_out_holds_at_once() {
    // `[reviews]` is what lets herdd file `review.start`. Adding it, or more rounds, waits for
    // the owner's approve; taking it out, or fewer rounds, applies at once. The mistake this
    // catches: a table that was free to add, so that any process that can write the profile
    // could have herd start reviewers.
    let p = example("policy.toml");
    assert!(
        !p.lines().any(|l| l.trim_start().starts_with("[reviews]")),
        "the example leaves the table commented out"
    );
    let with = |n: u32| format!("{p}\n[reviews]\nrounds = {n}\n");
    let bare = format!("{p}\n[reviews]\n");
    let c = |a: &str, l: &str| classify("policy.toml", Some(a), l);
    assert_eq!(c(&p, &bare), ChangeClass::Guarded, "the table is new");
    assert_eq!(c(&bare, &p), ChangeClass::Tighten, "the table is gone");
    assert_eq!(c(&with(2), &with(3)), ChangeClass::Guarded, "more rounds");
    assert_eq!(c(&with(3), &with(1)), ChangeClass::Tighten, "fewer rounds");
    assert_eq!(
        c(&bare, &with(2)),
        ChangeClass::Free,
        "the default, written out"
    );
    let summary = |a: &str, l: &str| herd_profile::diff::summary("policy.toml", Some(a), Some(l));
    let s = summary(&p, &bare);
    assert!(
        s.iter().any(|x| x
            == "adds [reviews]: herd files review.start for each pull request whose ready gate \
                passes a head with no verdict, at that kind's level, at most 2 rounds for one \
                item"),
        "{s:?}"
    );
    let s = summary(&bare, &p);
    assert!(
        s.iter().any(|x| x
            == "removes [reviews]: herd files no review.start, and withdraws the ones that wait"),
        "{s:?}"
    );
    let s = summary(&with(2), &with(1));
    assert!(
        s.iter()
            .any(|x| x == "lowers reviews.rounds from 2 to 1 for one item"),
        "{s:?}"
    );
}

/// The mistake this catches: reading a missing `max_workers` as "no limit", the loosest
/// value. It is the tightest: without it herd starts no item by itself. So setting it or
/// raising it loosens and waits for the owner, and lowering it or taking it out tightens and
/// holds at once. `max_workers_per_plan` only narrows what `max_workers` allows, so for it a
/// missing value is still the loosest.
#[test]
fn setting_or_raising_max_workers_waits_and_lowering_or_removing_it_holds_at_once() {
    let p = example("policy.toml");
    let with = |n: u32, per: u32| {
        format!("{p}\n[dispatch]\nmax_workers = {n}\nmax_workers_per_plan = {per}\n")
    };
    let bare = format!("{p}\n[dispatch]\n");
    let c = |a: &str, l: &str| classify("policy.toml", Some(a), l);
    use ChangeClass::{Guarded, Tighten};
    // (approved, live, class, what the row is)
    let rows = [
        (bare.clone(), with(1, 0), Guarded, "max_workers set"),
        (bare.clone(), with(8, 0), Guarded, "max_workers set"),
        (with(1, 0), with(2, 0), Guarded, "max_workers raised"),
        (with(2, 0), with(1, 0), Tighten, "max_workers lowered"),
        (with(2, 0), bare.clone(), Tighten, "max_workers removed"),
        (with(2, 0), with(0, 0), Tighten, "max_workers set to 0"),
        (
            bare.clone(),
            with(0, 1),
            Tighten,
            "a limit for one plan set",
        ),
        (
            with(0, 3),
            with(0, 1),
            Tighten,
            "the limit for one plan lowered",
        ),
        (
            with(0, 1),
            with(0, 3),
            Guarded,
            "the limit for one plan raised",
        ),
        (
            with(0, 3),
            bare.clone(),
            Guarded,
            "the limit for one plan removed",
        ),
        (
            with(2, 3),
            with(2, 0),
            Guarded,
            "the limit for one plan removed",
        ),
        // One loosening makes the file guarded whatever else it tightens.
        (
            with(2, 1),
            with(1, 3),
            Guarded,
            "lowered, and one plan raised",
        ),
        (
            with(1, 3),
            with(2, 1),
            Guarded,
            "raised, and one plan lowered",
        ),
        (
            with(0, 3),
            with(2, 3),
            Guarded,
            "set beside a limit for one plan",
        ),
        // Removing `max_workers` while setting the limit for one plan only tightens.
        (with(2, 0), with(0, 2), Tighten, "removed, and one plan set"),
        (with(4, 4), with(2, 2), Tighten, "both lowered"),
    ];
    for (approved, live, class, what) in &rows {
        assert_eq!(c(approved, live), *class, "{what}");
    }
    // The owner's review says what the change does.
    let summary = |a: &str, l: &str| herd_profile::diff::summary("policy.toml", Some(a), Some(l));
    let has = |a: &str, l: &str, line: &str| {
        let s = summary(a, l);
        assert!(s.iter().any(|x| x == line), "{line:?} not in {s:?}");
    };
    has(
        &bare,
        &with(2, 0),
        "sets dispatch.max_workers to 2: herd may start items by itself at the level of \
         dispatch.next, at most 2 workers at once",
    );
    has(
        &bare,
        &with(1, 0),
        "sets dispatch.max_workers to 1: herd may start items by itself at the level of \
         dispatch.next, at most 1 worker at once",
    );
    has(
        &with(2, 0),
        &bare,
        "removes dispatch.max_workers (it was 2): herd starts no item by itself and files \
         cards instead",
    );
    has(
        &with(2, 0),
        &with(4, 0),
        "raises dispatch.max_workers from 2 to 4 workers at once",
    );
    has(
        &with(4, 0),
        &with(2, 0),
        "lowers dispatch.max_workers from 4 to 2 workers at once",
    );
    has(
        &bare,
        &with(0, 2),
        "sets dispatch.max_workers_per_plan: dispatch.next waits while 2 workers run at once \
         in one plan",
    );
    has(
        &with(0, 3),
        &bare,
        "removes dispatch.max_workers_per_plan (it was 3): dispatch.next no longer waits for \
         workers running at once in one plan",
    );
    has(
        &with(0, 1),
        &with(0, 3),
        "raises dispatch.max_workers_per_plan from 1 to 3 workers at once in one plan",
    );
}

#[test]
fn merge_reach_grows_only_with_the_owners_click() {
    // Per repository: nothing < the merge queue < a direct merge. More waits; less, or a
    // repository taken out, holds at once.
    let p = example("policy.toml");
    let with = |table: &str| format!("{p}\n[merge]\n{table}\n");
    let queue = with("queue = [\"example-org/app\"]");
    let direct = with("direct = [\"example-org/app\"]");
    let c = |from: &str, to: &str| classify("policy.toml", Some(from), to);
    assert_eq!(c(&p, &queue), ChangeClass::Guarded, "a new repository");
    assert_eq!(c(&queue, &direct), ChangeClass::Guarded, "queue to direct");
    assert_eq!(c(&direct, &queue), ChangeClass::Tighten, "direct to queue");
    assert_eq!(c(&queue, &p), ChangeClass::Tighten, "taken out");
    // A repository in both lists is refused.
    let both = with("queue = [\"example-org/app\"]\ndirect = [\"example-org/app\"]");
    let errs = herd_profile::files::parse_policy(&both).unwrap_err();
    assert!(
        errs.iter().any(|e| e.message.contains("merge.queue too")),
        "{errs:?}"
    );
}

/// `[hand_back] parked`: `type` lets herd type its parked acts after a hand back by itself,
/// so a change to it waits for the owner; `cards` and `drop` type nothing by themselves and
/// apply at once. A missing table is `cards`, and another name is an error.
#[test]
fn hand_back_parked_type_waits_and_cards_or_drop_apply_at_once() {
    use herd_profile::files::{parse_policy, HandBackParked};
    let p = example("policy.toml");
    assert!(
        !p.contains("\n[hand_back]"),
        "the example's table is commented out"
    );
    assert_eq!(
        parse_policy(&p).unwrap().hand_back.parked,
        HandBackParked::Cards,
        "no table: cards"
    );
    let with = |v: &str| format!("{p}\n[hand_back]\nparked = \"{v}\"\n");
    for (v, want) in [
        ("cards", HandBackParked::Cards),
        ("type", HandBackParked::Type),
        ("drop", HandBackParked::Drop),
    ] {
        assert_eq!(parse_policy(&with(v)).unwrap().hand_back.parked, want);
    }
    assert!(parse_policy(&with("later")).is_err());
    let c = |acked: &str, live: &str| classify("policy.toml", Some(acked), live);
    assert_eq!(c(&p, &with("type")), ChangeClass::Guarded, "to type waits");
    assert_eq!(c(&with("drop"), &with("type")), ChangeClass::Guarded);
    assert_eq!(c(&with("type"), &p), ChangeClass::Tighten, "back to cards");
    assert_eq!(c(&with("type"), &with("drop")), ChangeClass::Tighten);
    assert_eq!(c(&p, &with("drop")), ChangeClass::Tighten);
    assert_eq!(c(&with("drop"), &p), ChangeClass::Tighten);
    // Writing the default out changes nothing herd does.
    assert_eq!(c(&p, &with("cards")), ChangeClass::Free);
    let said = herd_profile::diff::summary("policy.toml", Some(&p), Some(&with("type")));
    assert!(
        said.iter()
            .any(|l| l.starts_with("hand_back.parked from cards to type")),
        "{said:?}"
    );
}
