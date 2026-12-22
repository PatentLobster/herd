//! The checked removal path through the library, with injected fakes: fabricated facts for
//! `safety::vet_removal`, and a fake pane source handed to the command as a caller with its own
//! session view would do. Also the root gate against tampered registrations.

mod common;

use common::World;
use std::path::{Path, PathBuf};
use wt::config::Config;
use wt::error::Code;
use wt::git::worktree::{self, Worktree};
use wt::inuse::panes::{FixedPanes, Pane, PaneSource};
use wt::inuse::{Holder, Strength};
use wt::inventory::Facts;
use wt::ops::{rm, App};
use wt::repo::Repo;
use wt::safety::{self, RemoveOpts};

fn old_world() -> World {
    let mut w = World::new();
    w.set("clean", "recent_hours = 0");
    w
}

fn app(w: &World) -> App {
    // git children of this process must not read a real git config
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
        std::env::set_var("GIT_CONFIG_SYSTEM", "/dev/null");
    });
    let cfg = Config::load(&w.lib_env()).unwrap();
    App::new(cfg, w.root.clone())
}

struct Scene {
    w: World,
    repo: Repo,
    all: Vec<Worktree>,
    wt: Worktree,
    path: PathBuf,
}

fn scene() -> Scene {
    let w = old_world();
    let parent = w.repo("app");
    let path = w.wt(&["new", "app", "feature/x"]).ok().path();
    let repo = Repo::at(parent);
    let a = app(&w);
    let all = worktree::list(&a.git, &repo.path).unwrap();
    let wt = all[1].clone();
    Scene {
        w,
        repo,
        all,
        wt,
        path,
    }
}

/// A clean, finished, old worktree nobody uses.
fn clean_facts() -> Facts {
    Facts {
        managed: true,
        movable: true,
        tracked: Some(0),
        untracked: Some(0),
        ignored_keep: Some(vec![]),
        unique: Some(0),
        in_main: Some(true),
        reachable: Some(true),
        touched_h: Some(100.0),
        ..Facts::default()
    }
}

fn holder(kind: &'static str, strength: Strength) -> Holder {
    Holder {
        kind,
        strength,
        label: format!("{kind}:1"),
        pid: Some(1),
    }
}

fn vet(s: &Scene, facts: &Facts, opts: &RemoveOpts) -> Result<safety::RemovalTicket, Code> {
    let a = app(&s.w);
    safety::vet_removal(&a.cfg, &s.repo, &s.wt, &s.all, facts, opts).map_err(|e| e.code)
}

fn forced() -> RemoveOpts {
    RemoveOpts {
        force: true,
        reason: Some("test".into()),
        soft_block: false,
    }
}

#[test]
fn vet_removal_refuses_in_the_documented_order() {
    let s = scene();
    let plain = RemoveOpts::default();
    // nothing in the way
    let t = vet(&s, &clean_facts(), &plain).unwrap();
    assert!(!t.forced() && !t.git_force() && !t.needs_snapshot() && t.overrode().is_empty());
    assert_eq!(t.canon(), s.path.as_path());

    // everything in the way at once: the first refusal in the table is the one reported
    let everything = Facts {
        unknown: vec!["status".into()],
        locked: Some("manual".into()),
        holders: vec![holder("cwd", Strength::Hard)],
        tracked: Some(2),
        submodules: true,
        ..clean_facts()
    };
    assert_eq!(vet(&s, &everything, &plain).unwrap_err(), Code::Unverified);
    let f = Facts {
        unknown: vec![],
        ..everything.clone()
    };
    assert_eq!(vet(&s, &f, &plain).unwrap_err(), Code::Locked);
    let f = Facts { locked: None, ..f };
    assert_eq!(vet(&s, &f, &plain).unwrap_err(), Code::InUse);
    let f = Facts {
        holders: vec![],
        ..f
    };
    assert_eq!(vet(&s, &f, &plain).unwrap_err(), Code::Unsaved);
    let f = Facts {
        tracked: Some(0),
        ..f
    };
    assert_eq!(vet(&s, &f, &plain).unwrap_err(), Code::Submodules);
}

#[test]
fn force_overrides_holders_and_unsaved_work_but_not_unknowns_or_live_locks() {
    let s = scene();
    let busy = Facts {
        holders: vec![holder("cwd", Strength::Hard)],
        tracked: Some(1),
        untracked: Some(1),
        ignored_keep: Some(vec![".env".into()]),
        reachable: Some(false),
        submodules: true,
        ..clean_facts()
    };
    let t = vet(&s, &busy, &forced()).unwrap();
    assert!(t.forced() && t.git_force() && t.needs_snapshot() && t.needs_head_rescue());
    assert_eq!(
        t.overrode(),
        ["in_use", "unsaved", "ignored", "unreachable", "submodules"]
    );
    assert_eq!(t.ignored(), [".env"]);
    assert_eq!(t.reason(), Some("test"));

    // never overridden
    let unknown = Facts {
        unknown: vec!["cwd".into()],
        ..clean_facts()
    };
    assert_eq!(vet(&s, &unknown, &forced()).unwrap_err(), Code::Unverified);
    let locked = Facts {
        locked: Some("kept on purpose".into()),
        ..clean_facts()
    };
    assert_eq!(vet(&s, &locked, &forced()).unwrap_err(), Code::Locked);
    // a stale lock is released instead
    let stale = Facts {
        locked: Some("agent (pid 99999999)".into()),
        lock_stale: true,
        ..clean_facts()
    };
    assert!(vet(&s, &stale, &RemoveOpts::default())
        .unwrap()
        .unlock_first());
    // force without a reason is a usage error
    let no_reason = RemoveOpts {
        force: true,
        reason: None,
        soft_block: false,
    };
    assert_eq!(
        vet(&s, &clean_facts(), &no_reason).unwrap_err(),
        Code::Usage
    );
}

#[test]
fn soft_signals_warn_or_block_and_some_unknowns_do_not_matter_for_rm() {
    let s = scene();
    let soft = Facts {
        holders: vec![holder("transcript", Strength::Soft)],
        touched_h: Some(0.5),
        ..clean_facts()
    };
    // default: warnings on the ticket
    let a = app(&s.w);
    let mut cfg = a.cfg.clone();
    cfg.recent_hours = 24.0;
    let t =
        safety::vet_removal(&cfg, &s.repo, &s.wt, &s.all, &soft, &RemoveOpts::default()).unwrap();
    let codes: Vec<&str> = t.warnings().iter().map(|(c, _)| c.as_str()).collect();
    assert_eq!(codes, ["mentioned", "recent"]);
    // strict: refused as "in use"
    let strict = RemoveOpts {
        soft_block: true,
        ..RemoveOpts::default()
    };
    let e = safety::vet_removal(&cfg, &s.repo, &s.wt, &s.all, &soft, &strict).unwrap_err();
    assert_eq!(e.code, Code::InUse);
    // strict, and only a soft fact that could not be read: "unverified"
    let unread = Facts {
        touched_h: None,
        unknown: vec!["touched".into()],
        ..clean_facts()
    };
    let e = safety::vet_removal(&cfg, &s.repo, &s.wt, &s.all, &unread, &strict).unwrap_err();
    assert_eq!(e.code, Code::Unverified);
    assert!(safety::vet_removal(
        &cfg,
        &s.repo,
        &s.wt,
        &s.all,
        &unread,
        &RemoveOpts::default()
    )
    .is_ok());
    // whether the branch is finished decides `clean`, not `rm`
    let unfinished_unknown = Facts {
        unique: None,
        in_main: None,
        unknown: vec!["unique".into(), "in_main".into()],
        ..clean_facts()
    };
    assert!(vet(&s, &unfinished_unknown, &RemoveOpts::default()).is_ok());
}

#[test]
fn the_gate_refuses_whatever_the_facts_say() {
    let s = scene();
    let a = app(&s.w);
    // the parent entry itself
    let parent = s.all[0].clone();
    let e = safety::vet_removal(&a.cfg, &s.repo, &parent, &s.all, &clean_facts(), &forced())
        .unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
    // a made-up entry that git does not list
    let ghost = Worktree {
        path: s.w.worktrees.join("app/ghost"),
        ..s.wt.clone()
    };
    std::fs::create_dir_all(&ghost.path).unwrap();
    let e = safety::vet_removal(&a.cfg, &s.repo, &ghost, &s.all, &clean_facts(), &forced())
        .unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
    // the roots
    for root in [&s.w.repos, &s.w.worktrees] {
        let entry = Worktree {
            path: root.to_path_buf(),
            ..s.wt.clone()
        };
        let e = safety::vet_removal(&a.cfg, &s.repo, &entry, &s.all, &clean_facts(), &forced())
            .unwrap_err();
        assert_eq!(e.code, Code::OutsideRoots, "{}", root.display());
    }
    // a repo that is not a managed parent
    let foreign = Repo::at(s.w.repo_at(&s.w.root.join("elsewhere/foreign")));
    let e = safety::vet_removal(&a.cfg, &foreign, &s.wt, &s.all, &clean_facts(), &forced())
        .unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
}

fn admin_dir(w: &World, worktree: &Path) -> PathBuf {
    PathBuf::from(w.git(
        worktree,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    ))
}

#[test]
fn a_registration_that_points_at_something_else_is_never_followed() {
    // git derives a worktree's path from the `gitdir` file in its admin folder. A registration
    // that was edited (or broken by a move) can name any folder on disk.
    let w = old_world();
    let app_repo = w.repo("app");
    let other = w.repo("other");
    w.commit(&other, "precious.txt", "do not lose\n");
    let made = w.wt(&["new", "app", "feature/x"]).ok().path();
    let admin = admin_dir(&w, &made);

    // 1. pointed at another parent checkout
    std::fs::write(
        admin.join("gitdir"),
        format!("{}\n", other.join(".git").display()),
    )
    .unwrap();
    let listed = w.git(&app_repo, &["worktree", "list", "--porcelain"]);
    assert!(
        listed.contains(&format!("worktree {}", other.display())),
        "git now lists the other parent as a worktree of app:\n{listed}"
    );
    for args in [
        vec!["rm", "app", "feature/x", "--json"],
        vec![
            "rm",
            "app",
            "feature/x",
            "--force",
            "--reason",
            "x",
            "--json",
        ],
    ] {
        let r = w.wt(&args);
        assert_eq!(r.code, 5, "{args:?}: {}", r.stderr);
        assert_eq!(r.json()["error"]["code"], "outside_roots");
    }
    let r = w.wt(&["clean", "--apply", "--json"]);
    assert!(other.join("precious.txt").is_file() && other.join(".git").is_dir());
    assert_ne!(
        r.json()["result"]["rows"][0]["result"],
        "removed",
        "{}",
        r.stdout
    );

    // 2. pointed at a plain folder under the worktrees root that holds files
    let plain = w.worktrees.join("app/plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("precious.txt"), "do not lose\n").unwrap();
    std::fs::write(
        admin.join("gitdir"),
        format!("{}\n", plain.join(".git").display()),
    )
    .unwrap();
    let r = w.wt(&[
        "rm",
        "app",
        "feature/x",
        "--force",
        "--reason",
        "x",
        "--json",
    ]);
    // The folder has no `.git` file of its own: git can't check it, so nothing is removed,
    // and wt writes no `.git` file into it.
    assert_eq!(r.code, 9, "{}", r.stderr);
    assert!(plain.join("precious.txt").is_file());
    assert!(!plain.join(".git").exists());
    // `clean --apply` keeps the registration (git calls it prunable) and the folder
    w.wt(&["clean", "--apply"]).ok();
    assert!(plain.join("precious.txt").is_file());
    assert!(
        made.join("README.md").is_file(),
        "the real worktree folder too"
    );
}

#[test]
fn an_injected_pane_source_holds_a_worktree_and_wt_runs_without_one() {
    let s = scene();
    let args = rm::RmArgs {
        target: vec!["app".into(), "feature/x".into()],
        ..rm::RmArgs::default()
    };
    // a caller with its own view of sessions hands it in
    let mut a = app(&s.w);
    let source: Box<dyn PaneSource> = Box::new(FixedPanes {
        name: "daemon".into(),
        panes: Ok(vec![
            Pane {
                id: "worker-7".into(),
                cwds: vec![s.path.join("src").display().to_string()],
            },
            Pane {
                id: "planner".into(),
                cwds: vec![s.w.home.display().to_string()],
            },
        ]),
    });
    a.panes = Some(source);
    let e = rm::run(&mut a, &args).unwrap_err();
    assert_eq!(e.code, Code::InUse);
    assert!(
        e.message.contains("is in use by daemon:worker-7"),
        "{}",
        e.message
    );
    let holders = e.details.as_ref().unwrap()["holders"].as_array().unwrap();
    assert_eq!(holders[0]["kind"], "pane");
    assert!(s.path.is_dir());

    // a source that fails: a warning, and the other probes decide
    let mut a = app(&s.w);
    a.panes = Some(Box::new(FixedPanes {
        name: "daemon".into(),
        panes: Err("socket not found".into()),
    }));
    let dry = rm::RmArgs {
        dry_run: true,
        ..args.clone()
    };
    rm::run(&mut a, &dry).unwrap();
    assert!(a
        .warnings
        .iter()
        .any(|w| w.code == "pane_snapshot" && w.message.contains("socket not found")));
    assert!(s.path.is_dir());

    // no source at all: the default
    let mut a = app(&s.w);
    assert!(a.panes.is_none());
    rm::run(&mut a, &args).unwrap();
    assert!(!s.path.exists());
}
