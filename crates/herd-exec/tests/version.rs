//! The harness version herd reads from `<executable> --version` (`first_version`): the first
//! `x.y.z`, with a build suffix that follows it right after a `-`.

use herd_exec::first_version;

#[test]
fn the_version_keeps_a_build_suffix_and_nothing_after_a_space() {
    for (out, want) in [
        ("2.1.325 (Claude Code)\n", Some("2.1.325")),
        ("codex-cli 0.154.0\n", Some("0.154.0")),
        ("1.6.1\n", Some("1.6.1")),
        // Cursor's `cursor-agent --version`: a date and the build hash
        ("2026.09.02-c22c1a3\n", Some("2026.09.02-c22c1a3")),
        ("2026.09.15-d2fe57e", Some("2026.09.15-d2fe57e")),
        ("v1.2.3-beta.1", Some("1.2.3-beta")),
        ("1.2.3- next", Some("1.2.3")),
        ("é 1.2.3-ab_c", Some("1.2.3-ab")),
        ("1.2.3.4-x", Some("1.2.3")),
        ("version 1.2", None),
        ("", None),
    ] {
        assert_eq!(first_version(out).as_deref(), want, "{out:?}");
    }
}

#[test]
fn the_probe_runs_the_manifests_executable_not_the_kind() {
    use herd_exec::{ProcessVersionProbe, VersionProbe};
    // herdr's kind `cursor` runs `cursor-agent`; `cursor` itself may be another program.
    let dir = herd_testkit::test_dir();
    let bin = dir.path().join("cursor-agent");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&bin, "#!/bin/sh\necho 2026.09.02-c22c1a3\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut m = herd_profile::harness::Manifests::builtin()
        .get("cursor")
        .unwrap()
        .clone();
    assert_eq!(m.herdr_kind, "cursor");
    m.probe.executable = bin.to_string_lossy().into_owned();
    m.herdr_kind = dir
        .path()
        .join("no-such-kind")
        .to_string_lossy()
        .into_owned();
    let probe = ProcessVersionProbe::new();
    assert_eq!(probe.version(&m).as_deref(), Some("2026.09.02-c22c1a3"));
}
