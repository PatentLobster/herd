//! `herd-<name>` on `PATH` (cli.md section 3): an unknown verb runs that program with the
//! remaining arguments and exits with its code; none found is exit 2.

use std::ffi::OsString;
use std::path::PathBuf;

/// The `herd-<name>` executable on `PATH`, if any.
pub fn find(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') || name.starts_with('-') {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(format!("herd-{name}"));
        if p.is_file() {
            use std::os::unix::fs::PermissionsExt;
            if p.metadata()
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
    }
    None
}

/// Every `herd-<name>` found on `PATH`.
pub fn list() -> Vec<String> {
    let mut out = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if let Some(rest) = n.strip_prefix("herd-") {
                        if !out.iter().any(|x| x == rest) {
                            out.push(rest.to_string());
                        }
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// Runs `herd-<name>`; the environment (with `HERD_HOME` and the caller-context variables)
/// passes on.
pub fn run(name: &str, args: &[OsString], herd_home: Option<&std::path::Path>) -> u8 {
    let Some(p) = find(name) else {
        eprintln!("herd: unknown verb {name} (no herd-{name} on PATH); run `herd --help`");
        return 2;
    };
    let mut cmd = std::process::Command::new(p);
    cmd.args(args);
    if let Some(h) = herd_home {
        cmd.env("HERD_HOME", h);
    }
    match cmd.status() {
        Ok(s) => s.code().map(|c| c.clamp(0, 255) as u8).unwrap_or(1),
        Err(e) => {
            eprintln!("herd: cannot run herd-{name}: {e}");
            1
        }
    }
}
