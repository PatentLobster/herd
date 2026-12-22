//! `artifacts doctor`: config, root, state, history (and a remote, if any), who holds the port,
//! the browser, links in the store, hard links, temporary files a killed write left, folders
//! without `meta.json` or past a limit, and `meta.json` files that were skipped. It reads and
//! reports; it changes nothing.

use crate::check::find_chrome;
use crate::config::HistoryMode;
use crate::error::Result;
use crate::output::Outcome;
use crate::paths::{self, Dir, Kind};
use crate::probe::{self, Probe};
use crate::store::{self, Key, Store};
use serde_json::{json, Value};

fn item(id: &str, name: &str, ok: bool, note: impl Into<String>) -> Value {
    json!({"id": id, "name": name, "ok": ok, "note": note.into()})
}

fn few(items: &[String]) -> String {
    let mut shown = items.iter().take(20).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > 20 {
        shown.push_str(&format!(" (+{} more)", items.len() - 20));
    }
    shown
}

/// Every symbolic link below `dir`, as paths relative to the root.
fn links(dir: &Dir, at: &str, depth: u32, out: &mut Vec<String>) {
    if depth > 64 {
        return;
    }
    for name in dir.names().unwrap_or_default() {
        let here = if at.is_empty() { name.clone() } else { format!("{at}/{name}") };
        match dir.stat(&name) {
            Ok(Some(s)) if s.kind == Kind::Symlink => out.push(here),
            Ok(Some(s)) if s.kind == Kind::Dir => {
                // The repository and the trash are not served and not listed.
                if depth == 0 && name.starts_with('.') {
                    continue;
                }
                if let Ok(sub) = dir.open_dir(&name) {
                    links(&sub, &here, depth + 1, out);
                }
            }
            _ => {}
        }
    }
}

/// Regular files below an artifact folder with more than one name (hard links), as paths
/// relative to the root. The server opens them like any file; one can name a file outside the
/// store.
fn hard_links(dir: &Dir, at: &str, depth: u32, out: &mut Vec<String>) {
    if depth > 64 {
        return;
    }
    for name in dir.names().unwrap_or_default() {
        let here = format!("{at}/{name}");
        match dir.stat(&name) {
            Ok(Some(s)) if s.kind == Kind::File && s.nlink > 1 => out.push(here),
            Ok(Some(s)) if s.kind == Kind::Dir && !name.starts_with('.') => {
                if let Ok(sub) = dir.open_dir(&name) {
                    hard_links(&sub, &here, depth + 1, out);
                }
            }
            _ => {}
        }
    }
}

pub fn run(store: &Store) -> Result<Outcome> {
    let cfg = store.config();
    let mut checks = Vec::new();
    checks.push(item(
        "config",
        "config file",
        true,
        cfg.file.as_ref().map_or("none; built-in defaults".to_string(), |p| p.display().to_string()),
    ));
    let root = store.root();
    match &root {
        Ok(Some((_, real))) => checks.push(item("root", "store root", true, real.display().to_string())),
        Ok(None) => checks.push(item(
            "root",
            "store root",
            true,
            format!("{} does not exist yet; `new` or `serve` creates it", cfg.root.display()),
        )),
        Err(e) => checks.push(item("root", "store root", false, e.message.clone())),
    }
    let state_note = if cfg.state.is_dir() {
        cfg.state.display().to_string()
    } else {
        format!("{} does not exist yet", cfg.state.display())
    };
    checks.push(item("state", "state folder", true, state_note));

    // History, and a remote that something else could push to.
    let git_dir = root.as_ref().ok().and_then(|r| r.as_ref()).map(|(_, real)| real.join(".git"));
    let (ok, note) = match (&cfg.history_mode, git_dir) {
        (HistoryMode::Off, _) => (true, "off (history.mode)".to_string()),
        (_, Some(git)) if git.exists() => {
            let remote = std::fs::read_to_string(git.join("config")).is_ok_and(|c| c.contains("[remote "));
            if remote {
                (false, "on; the store repository has a remote configured: `artifacts` never pushes, but something else could".to_string())
            } else if crate::history::is_work_tree(store) {
                (true, "on; local repository, no remote".to_string())
            } else {
                (false, "a .git is there but git does not see a work tree".to_string())
            }
        }
        _ => (true, "off: the store root is not a git repository (`artifacts` never creates one)".to_string()),
    };
    checks.push(item("history", "local history", ok, note));

    let (ok, note) = match probe::ask(cfg.port) {
        Probe::Nothing => (true, format!("nothing listens on port {}; start `artifacts serve`", cfg.port)),
        Probe::Other => (false, format!("port {} is held by another program", cfg.port)),
        Probe::Artifacts { version, store_id } => {
            if store.store_id().is_ok_and(|id| id == store_id) {
                (true, format!("port {}: this store is being served (artifacts {version})", cfg.port))
            } else {
                (false, format!("port {}: an `artifacts` server for another store", cfg.port))
            }
        }
    };
    checks.push(item("port", "content port", ok, note));

    match find_chrome(cfg) {
        Some(p) => checks.push(item("browser", "browser for check", true, p.display().to_string())),
        None => checks.push(item(
            "browser",
            "browser for check",
            false,
            "no Chrome or Chromium found; set check.chrome or ARTIFACTS_CHROME",
        )),
    }

    let mut found_links = Vec::new();
    let mut bad_names = Vec::new();
    let mut no_meta = Vec::new();
    let mut heavy = Vec::new();
    let mut hard = Vec::new();
    let mut temps = Vec::new();
    if let Ok(Some((dir, _))) = &root {
        links(dir, "", 0, &mut found_links);
        for category in dir.names().unwrap_or_default().iter().filter(|n| !n.starts_with('.')) {
            let Ok(cdir) = dir.open_dir(category) else { continue };
            if !paths::is_read_name(category) {
                bad_names.push(category.clone());
                continue;
            }
            for slug in cdir.names().unwrap_or_default().iter().filter(|n| !n.starts_with('.')) {
                let Ok(adir) = cdir.open_dir(slug) else { continue };
                let Some(key) = Key::new(category, slug) else {
                    bad_names.push(format!("{category}/{slug}"));
                    continue;
                };
                if !matches!(adir.stat(crate::meta::FILE), Ok(Some(_))) {
                    no_meta.push(key.path());
                }
                if let Some(why) = store.weight(&key).ok().and_then(|w| store.over_limit(&w)) {
                    heavy.push(format!("{} ({why})", key.path()));
                }
                hard_links(&adir, &key.path(), 0, &mut hard);
                temps.extend(store::stale_temps(&adir).into_iter().map(|t| format!("{}/{t}", key.path())));
            }
        }
    }
    let none = |v: &[String], yes: &str| if v.is_empty() { "none".to_string() } else { format!("{yes}: {}", few(v)) };
    checks.push(item(
        "links",
        "symbolic links in the store",
        found_links.is_empty(),
        none(&found_links, "never followed, so not served"),
    ));
    checks.push(item(
        "hard_links",
        "files with more than one name",
        hard.is_empty(),
        none(&hard, "served like any file; a hard link can name a file outside the store"),
    ));
    checks.push(item(
        "temporary",
        "temporary files left by a killed write",
        temps.is_empty(),
        none(&temps, "never served or committed; the next `add` to that artifact removes them"),
    ));
    checks.push(item("names", "folder names", bad_names.is_empty(), none(&bad_names, "neither listed nor served")));
    checks.push(item(
        "no_meta",
        "folders without meta.json",
        no_meta.is_empty(),
        none(&no_meta, "served but not listed"),
    ));
    checks.push(item("limits", "folders past a limit", heavy.is_empty(), none(&heavy, "past a limit of `add`")));
    let skipped: Vec<String> = store
        .list()
        .map(|l| l.skipped.iter().map(|s| format!("{} ({})", s.path, s.reason)).collect())
        .unwrap_or_default();
    checks.push(item("meta", "meta.json files skipped", skipped.is_empty(), none(&skipped, "not listed")));

    let plain = checks
        .iter()
        .map(|c| {
            format!(
                "{} {}: {}",
                if c["ok"] == true { "ok  " } else { "WARN" },
                c["name"].as_str().unwrap_or(""),
                c["note"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Outcome { plain, result: json!({"checks": checks}), warnings: Vec::new() })
}
