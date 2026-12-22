//! `[probe].newer` (harness.md section 2, profile.md sections 4 and 7): the owner may let herd
//! run a later harness version on the tested version's checks, within a stated limit. Off by
//! default; setting or widening it waits for the owner, taking it out applies at once.

use herd_profile::ack::{classify, scan, ChangeClass};
use herd_profile::harness::{newer_within, Manifest, Manifests, Newer};
use herd_testkit::temp_home;

fn claude(ms: &Manifests) -> &Manifest {
    ms.get("claude").unwrap()
}

fn with_override(text: &str) -> Manifests {
    let th = temp_home();
    let dir = th.home.profile_dir().join("harness");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("claude.override.toml"), text).unwrap();
    Manifests::with_dir(&dir).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn only_later_versions_within_the_limit_are_covered() {
    // Catches a comparison that lets an older, an equal-but-rebuilt, a prerelease or an
    // unreadable version through, or that reads "patch" as "anything newer".
    let patch = |t: &str, r: &str| newer_within(t, r, Newer::Patch);
    let minor = |t: &str, r: &str| newer_within(t, r, Newer::Minor);
    assert!(patch("2.1.351", "2.1.353"));
    assert!(patch("2.1.351", "2.1.1000"));
    assert!(!patch("2.1.351", "2.2.0"), "a new minor stops under patch");
    assert!(!patch("2.1.351", "3.0.0"));
    assert!(
        !patch("2.1.351", "2.1.351"),
        "the same version is not later"
    );
    assert!(!patch("2.1.351", "2.1.350"), "never older");
    assert!(!patch("2.1.351", "2.0.999"));
    assert!(minor("2.1.351", "2.1.352"));
    assert!(minor("2.1.351", "2.2.0"));
    assert!(minor("2.1.351", "2.9.1"));
    assert!(!minor("2.1.351", "3.0.0"), "a new major always stops");
    assert!(!minor("2.1.351", "2.1.300"));
    assert!(!minor("2.1.351", "1.9.999"));
    // A suffix: Cursor's build hash on both sides counts only by its numbers; a prerelease
    // of a version tested without one is never covered.
    assert!(patch("2026.09.02-c22c1a3", "2026.09.15-d2fe57e"));
    assert!(!patch("2026.09.02-c22c1a3", "2026.09.02-d2fe57e"));
    assert!(!patch("2026.09.02-c22c1a3", "2026.10.01-d2fe57e"));
    assert!(minor("2026.09.02-c22c1a3", "2026.10.01-d2fe57e"));
    assert!(!patch("2026.09.02-c22c1a3", "2026.09.15"));
    assert!(!patch("2.1.351", "2.1.353-beta"));
    // Not a version herd can order.
    for bad in [
        "",
        "2.1",
        "2.1.353.1",
        "v2.1.353",
        "2.1.x",
        "2.1.353-",
        " 2.1.353",
        "2.1.+3",
    ] {
        assert!(!patch("2.1.351", bad), "{bad:?}");
        assert!(!minor(bad, "2.1.353"), "{bad:?}");
    }
}

#[test]
fn without_newer_only_the_tested_version_has_checks() {
    // Catches a default that is not today's exact-version rule.
    let ms = Manifests::builtin();
    for m in ms.iter() {
        assert_eq!(m.probe.newer, None, "{} is off by default", m.id);
        let tested = m.tested_version().unwrap();
        assert_eq!(m.checks_for(tested), Some(tested));
    }
    let c = claude(&ms);
    assert_eq!(c.checks_for("2.1.353"), None);
    assert_eq!(c.checks_for("2.1.330"), None);
    assert_eq!(
        c.checks_for(" 2.1.351"),
        None,
        "compared exactly, as before"
    );
}

#[test]
fn an_override_sets_newer_and_herd_uses_the_tested_checks_within_it() {
    // Catches an override whose `newer` is dropped, or applied past its limit.
    let ms = with_override("[probe]\nnewer = \"patch\"\n");
    let c = claude(&ms);
    assert_eq!(c.probe.newer, Some(Newer::Patch));
    assert_eq!(
        c.tested_version(),
        Some("2.1.351"),
        "tested stays the built-in's"
    );
    assert_eq!(c.checks_for("2.1.351"), Some("2.1.351"));
    assert_eq!(c.checks_for("2.1.353"), Some("2.1.351"));
    assert_eq!(c.checks_for("2.2.0"), None);
    assert_eq!(c.checks_for("2.1.330"), None);
    // The other harnesses are untouched.
    assert_eq!(ms.get("codex").unwrap().probe.newer, None);

    let ms = with_override("[probe]\ntested = \"=2.1.330\"\nnewer = \"minor\"\n");
    let c = claude(&ms);
    assert_eq!(c.checks_for("2.2.0"), Some("2.1.330"));
    assert_eq!(c.checks_for("2.1.325"), None);

    // Any other value is an error, so a typo never turns the setting into something else.
    let th = temp_home();
    let dir = th.home.profile_dir().join("harness");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("claude.override.toml"),
        "[probe]\nnewer = \"major\"\n",
    )
    .unwrap();
    let e = Manifests::with_dir(&dir).unwrap_err();
    assert_eq!(e[0].file, "harness/claude.override.toml");
    // A full manifest carries it under [probe] too.
    let text = herd_profile::harness::builtin_text("codex")
        .unwrap()
        .replace("tested = ", "newer = \"patch\"\ntested = ");
    let m = Manifest::parse("harness/codex.toml", &text).unwrap();
    assert_eq!(m.checks_for("0.154.2"), Some("0.154.0"));
}

#[test]
fn setting_or_widening_newer_waits_and_taking_it_out_applies_at_once() {
    // Catches a loosening that applies without the owner, and a taking-out that waits.
    let rel = "harness/claude.override.toml";
    let none = "notes = [\"x\"]\n";
    let patch = "notes = [\"x\"]\n[probe]\nnewer = \"patch\"\n";
    let minor = "notes = [\"x\"]\n[probe]\nnewer = \"minor\"\n";
    assert_eq!(
        classify(rel, None, patch),
        ChangeClass::Guarded,
        "a new file"
    );
    assert_eq!(classify(rel, Some(none), patch), ChangeClass::Guarded);
    assert_eq!(classify(rel, Some(patch), minor), ChangeClass::Guarded);
    assert_eq!(classify(rel, Some(patch), none), ChangeClass::Tighten);
    assert_eq!(classify(rel, Some(minor), patch), ChangeClass::Tighten);
    assert_eq!(
        classify(rel, Some(patch), "notes = [\"x\"]\n[probe]\n"),
        ChangeClass::Tighten,
        "an empty [probe] left behind"
    );
    // Anything else in the same change waits, as every manifest change does.
    assert_eq!(
        classify(rel, Some(patch), "notes = [\"y\"]\n"),
        ChangeClass::Guarded
    );
    assert_eq!(
        classify(
            rel,
            Some(patch),
            "notes = [\"x\"]\n[probe]\ntested = \"=2.1.330\"\n"
        ),
        ChangeClass::Guarded
    );
    assert_eq!(
        classify(rel, Some(patch), &format!("# a comment\n{patch}")),
        ChangeClass::Guarded,
        "no other change becomes free"
    );
    // The same in a full manifest.
    let full = herd_profile::harness::builtin_text("claude").unwrap();
    let with = full.replace("tested = ", "newer = \"patch\"\ntested = ");
    let rel = "harness/claude.toml";
    assert_eq!(classify(rel, Some(full), &with), ChangeClass::Guarded);
    assert_eq!(classify(rel, Some(&with), full), ChangeClass::Tighten);
    let other = full.replace("ready_timeout_ms = 20000", "ready_timeout_ms = 30000");
    assert_eq!(classify(rel, Some(&with), &other), ChangeClass::Guarded);
}

#[test]
fn removing_an_override_that_holds_only_newer_tightens() {
    // Catches a removed file that keeps `newer` in force (herd keeps the acknowledged copy of
    // a removed file that waits), and a removal that takes `tested` with it at once.
    let th = temp_home();
    let home = &th.home;
    let dir = home.profile_dir().join("harness");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("claude.override.toml"),
        "[probe]\nnewer = \"patch\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("codex.override.toml"),
        "[probe]\ntested = \"=0.154.0\"\nnewer = \"patch\"\n",
    )
    .unwrap();
    for f in scan(home).unwrap() {
        herd_profile::ack::install_acked(home, &f.rel, &f.ack_hash()).unwrap();
    }
    std::fs::remove_file(dir.join("claude.override.toml")).unwrap();
    std::fs::remove_file(dir.join("codex.override.toml")).unwrap();
    let states = scan(home).unwrap();
    let class = |rel: &str| states.iter().find(|f| f.rel == rel).unwrap().class;
    assert_eq!(class("harness/claude.override.toml"), ChangeClass::Tighten);
    assert_eq!(class("harness/codex.override.toml"), ChangeClass::Guarded);
}
