//! `WtCli::create` (wire.md section 12): herd runs `wt open|new NAME BRANCH --json` with the
//! `[paths]` roots and takes the path only from `wt`'s JSON answer. A fake `wt` script stands
//! in; nothing touches a real repository.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use herd_exec::{Worktrees, WtCli};

fn fake_wt(dir: &Path, answer: &str) -> PathBuf {
    let bin = dir.join("wt");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\necho \"$@ repos=$WT_REPOS_DIR root=$WT_ROOT\" > '{}/args'\ncat <<'JSON'\n{answer}\nJSON\n",
            dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn scratch(name: &str) -> tempfile_dir::Dir {
    tempfile_dir::Dir::new(name)
}

/// A temporary folder, removed on drop.
mod tempfile_dir {
    pub struct Dir(pub std::path::PathBuf);
    impl Dir {
        pub fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!(
                "herd-wt-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[test]
fn create_runs_wt_open_or_new_with_the_roots_and_reads_the_path() {
    let d = scratch("ok");
    let ok = r#"{"schema": 1, "ok": true, "command": "open", "result": {"repo": "app", "path": "/w/app/feat-x", "branch": "feat/x", "created": true}}"#;
    let wt = WtCli {
        bin: fake_wt(&d.0, ok),
        repos_root: "/r".into(),
        worktrees_root: "/w".into(),
    };
    assert_eq!(
        wt.create("example-org/app", "feat/x", true).unwrap(),
        PathBuf::from("/w/app/feat-x")
    );
    let args = std::fs::read_to_string(d.0.join("args")).unwrap();
    assert_eq!(args.trim(), "open app feat/x --json repos=/r root=/w");
    wt.create("example-org/app", "feat/x", false).unwrap();
    let args = std::fs::read_to_string(d.0.join("args")).unwrap();
    assert!(args.starts_with("new app feat/x --json"), "{args}");
}

#[test]
fn create_hands_back_wts_error_code_and_message() {
    let d = scratch("err");
    let err = r#"{"schema": 1, "ok": false, "command": "open", "error": {"code": "not_found", "exit": 6, "message": "no branch feat/x"}}"#;
    let wt = WtCli {
        bin: fake_wt(&d.0, err),
        repos_root: "/r".into(),
        worktrees_root: "/w".into(),
    };
    assert_eq!(
        wt.create("example-org/app", "feat/x", true).unwrap_err(),
        "not_found: no branch feat/x"
    );
    let wt = WtCli {
        bin: fake_wt(&d.0, "not json"),
        repos_root: "/r".into(),
        worktrees_root: "/w".into(),
    };
    assert!(wt
        .create("example-org/app", "feat/x", true)
        .unwrap_err()
        .contains("without its JSON answer"));
}
