//! Fresh `HERD_HOME`s and scratch directories under the workspace target dir.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use herd_protocol::Home;

/// A `HERD_HOME` that is removed when dropped.
pub struct TempHome {
    /// The home; its root is resolved (no symbolic links) and exists, mode 0700.
    pub home: Home,
    _dir: tempfile::TempDir,
}

impl TempHome {
    /// The root directory.
    pub fn path(&self) -> PathBuf {
        self.home.root()
    }
}

/// The workspace root: this crate lives in `<root>/crates/herd-testkit`.
pub fn workspace_root() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    p.canonicalize().unwrap_or(p)
}

/// The workspace target dir: `CARGO_TARGET_DIR` when set (relative to the workspace root if
/// relative), else `<workspace>/target`.
pub fn workspace_target_dir() -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(d) if !d.is_empty() => {
            let d = PathBuf::from(d);
            if d.is_absolute() {
                d
            } else {
                workspace_root().join(d)
            }
        }
        _ => workspace_root().join("target"),
    }
}

/// The temporary roots of rule P1a as herdd passes them.
pub(crate) fn temp_roots() -> Vec<PathBuf> {
    vec![
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
    ]
}

fn base(sub: &str) -> PathBuf {
    let dir = workspace_target_dir().join(sub);
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    dir.canonicalize().unwrap_or(dir)
}

/// A fresh `HERD_HOME` under `<workspace target>/herd-test-homes/`.
///
/// Panics unless the home passes `Home::check_placement` against `std::env::temp_dir()`,
/// `/tmp` and `/private/tmp`: tests must never weaken P1a to find a place.
pub fn temp_home() -> TempHome {
    let dir = tempfile::Builder::new()
        .prefix("h")
        .tempdir_in(base("herd-test-homes"))
        .expect("create a temporary HERD_HOME");
    let root = dir.path().canonicalize().expect("resolve the HERD_HOME");
    let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
    let home = Home::new(root);
    let errors = home.check_placement(&temp_roots());
    assert!(
        errors.is_empty(),
        "temp_home {} fails placement rule P1a: {errors:?}; set CARGO_TARGET_DIR to a short path outside the temporary directories",
        home.root().display()
    );
    TempHome { home, _dir: dir }
}

/// A fresh scratch directory under `<workspace target>/herd-test-scratch/`, removed when
/// dropped: repositories, worktrees, notes, artifacts stores and lock dirs of a test.
pub fn test_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("s")
        .tempdir_in(base("herd-test-scratch"))
        .expect("create a scratch directory")
}

/// `<workspace>/profiles/example`.
pub fn example_profile_dir() -> PathBuf {
    workspace_root().join("profiles").join("example")
}
