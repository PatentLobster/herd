//! `[probe].newer` at the typing gate (harness.md section 5, T2): with the owner's setting, a
//! later Claude Code runs on the tested version's composer checks, within the limit, and every
//! screen still has to pass them. One notice per version says which version runs on which
//! version's checks. On the fake herdr, the row bound to an idle Claude.

mod common;

use common::*;
use herd_exec::gate::{self, Pre, Typed};
use herd_profile::harness::Manifests;
use herd_protocol::Since;
use herd_store::model::EventQuery;
use herdr_client::AgentStatus;

/// Applies `claude.override.toml` with `newer = <limit>` (None: no override), as herdd does
/// when the owner approves the file or takes the setting out.
fn set_newer(f: &Fx, limit: Option<&str>) {
    let dir = herd_testkit::test_dir();
    let h = dir.path().join("harness");
    std::fs::create_dir_all(&h).unwrap();
    if let Some(l) = limit {
        std::fs::write(
            h.join("claude.override.toml"),
            format!("[probe]\nnewer = \"{l}\"\n"),
        )
        .unwrap();
    }
    let ms = Manifests::with_dir(&h).expect("manifests");
    f.set_profile(move |p| p.manifests = ms);
}

/// The texts of the `harness_version` notices so far.
async fn notices(f: &Fx) -> Vec<String> {
    let page = f
        .store
        .events(EventQuery::since(Since::Zero).limit(1000))
        .await
        .unwrap();
    page.events
        .iter()
        .filter(|e| e.kind == "notice.raised")
        .map(|e| e.payload.to_value())
        .filter(|p| p["kind"] == "harness_version")
        .map(|p| p["text"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The agent rests again with an empty composer after a typed line (the fake keeps it
/// working with the line on screen).
fn rest(f: &Fx) {
    f.status(AgentStatus::Idle);
    f.screen("idle-empty");
}

fn refused(pre: Pre) -> bool {
    pre == Pre::Refused("no_composer".into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_patch_is_typed_into_with_the_setting_and_refused_without_it() {
    // Catches a newer version typed into without the owner's setting, and a setting that is
    // read once and kept after the owner takes it out.
    let f = fx_with("2.1.353", None).await;
    assert!(refused(gate::precheck(&f.exec, &f.session).await));
    assert!(
        matches!(gate::type_once(&f.exec, &f.session, "go").await, Typed::Held(w) if w == "no_composer")
    );
    assert_eq!(f.prompts(), 0);

    set_newer(&f, Some("patch"));
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { version, checks, .. } if version == "2.1.353" && checks == CLAUDE
    ));
    assert_eq!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Typed
    );
    assert_eq!(f.prompts(), 1);

    // Taken out: refused again at once, nothing typed.
    set_newer(&f, None);
    rest(&f);
    assert!(refused(gate::precheck(&f.exec, &f.session).await));
    assert!(
        matches!(gate::type_once(&f.exec, &f.session, "go").await, Typed::Held(w) if w == "no_composer")
    );
    assert_eq!(f.prompts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_minor_and_an_older_version_stay_refused_under_patch() {
    // Catches a limit read as "anything newer", and a setting that reaches back to older
    // versions, even one whose patterns are built in (2.1.330).
    for running in ["2.2.0", "3.0.0", "2.1.350", "2.1.330", "2.1.353-beta"] {
        let f = fx_with(running, None).await;
        set_newer(&f, Some("patch"));
        assert!(
            refused(gate::precheck(&f.exec, &f.session).await),
            "{running}"
        );
        assert_eq!(f.prompts(), 0, "{running}");
    }
    // `minor` reaches a new minor, never a new major.
    let f = fx_with("2.2.0", None).await;
    set_newer(&f, Some("minor"));
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { checks, .. } if checks == CLAUDE
    ));
    let f = fx_with("3.0.0", None).await;
    set_newer(&f, Some("minor"));
    assert!(refused(gate::precheck(&f.exec, &f.session).await));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_screen_the_checks_do_not_recognise_is_never_typed_into() {
    // Catches the setting skipping the composer check: on a newer version every screen must
    // still pass the tested version's checks. The plan dialog (herdr shows it resting; a typed
    // line approves the plan) and a layout the checks do not know are both held.
    let f = fx_with("2.1.353", None).await;
    set_newer(&f, Some("patch"));
    f.screen("plan-dialog");
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Held(w) if w.starts_with("composer")
    ));
    assert!(matches!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Held(_)
    ));
    // The newer version draws its prompt with another character.
    let changed = screen("idle-empty").replace('❯', "›");
    let p = f.pane.clone();
    f.fake.with_model(move |m| m.set_screen(&p, &changed));
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Held(w) if w.starts_with("composer")
    ));
    assert!(matches!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Held(_)
    ));
    assert_eq!(f.prompts(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_notice_per_version_says_which_checks_it_runs_on() {
    // Catches a notice on every typed line, none at all, or one on the tested version itself.
    let f = fx_with(CLAUDE, None).await;
    set_newer(&f, Some("patch"));
    assert_eq!(
        gate::type_once(&f.exec, &f.session, "go").await,
        Typed::Typed
    );
    assert!(
        notices(&f).await.is_empty(),
        "the tested version raises none"
    );

    f.versions.set("claude", "2.1.353");
    for _ in 0..3 {
        rest(&f);
        assert!(matches!(
            gate::precheck(&f.exec, &f.session).await,
            Pre::Ready { .. }
        ));
        assert_eq!(
            gate::type_once(&f.exec, &f.session, "go").await,
            Typed::Typed
        );
    }
    let n = notices(&f).await;
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(
        n[0].contains("Claude Code 2.1.353") && n[0].contains("checks of 2.1.351"),
        "{}",
        n[0]
    );
    assert!(n[0].contains("newer = \"patch\""), "{}", n[0]);

    // The next update gets its own.
    f.versions.set("claude", "2.1.354");
    rest(&f);
    assert!(matches!(
        gate::precheck(&f.exec, &f.session).await,
        Pre::Ready { .. }
    ));
    let n = notices(&f).await;
    assert_eq!(n.len(), 2, "{n:?}");
    assert!(n[1].contains("2.1.354"), "{}", n[1]);
}
