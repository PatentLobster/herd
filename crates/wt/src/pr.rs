//! PR state lookups through `gh`, cached per repo.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::config::Config;
use crate::exec;
use crate::git::{refs, Git};
use crate::repo::Repo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    pub number: u64,
    /// `OPEN`, `MERGED` or `CLOSED`, as the host reports it.
    pub state: String,
    /// Head commit of the PR, when the cache has it.
    pub head: Option<String>,
}

impl PrInfo {
    /// v1 text: `#12 open`.
    pub fn short(&self) -> String {
        format!("#{} {}", self.number, self.state.to_lowercase())
    }
}

pub type PrMap = HashMap<String, PrInfo>;

/// Split a remote URL into (host, `owner/repo`). Handles `https://host/o/r(.git)`,
/// `ssh://git@host[:port]/o/r` and `git@host:o/r.git`.
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let rest = rest.rsplit_once('@').map(|(_, r)| r).unwrap_or(rest);
        let (hostport, path) = rest.split_once('/')?;
        (hostport.split(':').next()?.to_string(), path.to_string())
    } else {
        let rest = url.rsplit_once('@').map(|(_, r)| r).unwrap_or(url);
        let (host, path) = rest.split_once(':')?;
        if host.contains('/') {
            return None;
        }
        (host.to_string(), path.to_string())
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segs: Vec<&str> = path.split('/').collect();
    if host.is_empty() || segs.len() != 2 || segs.iter().any(|s| s.is_empty()) {
        return None;
    }
    Some((host.to_lowercase(), path.to_string()))
}

/// The newest PR (highest number) per head branch.
pub fn newest_by_branch(rows: &Value) -> PrMap {
    let mut best: PrMap = HashMap::new();
    for r in rows.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let (Some(branch), Some(number), Some(state)) = (
            r.get("headRefName").and_then(Value::as_str),
            r.get("number").and_then(Value::as_u64),
            r.get("state").and_then(Value::as_str),
        ) else {
            continue;
        };
        if best.get(branch).map(|b| number > b.number).unwrap_or(true) {
            best.insert(
                branch.to_string(),
                PrInfo {
                    number,
                    state: state.to_string(),
                    head: r
                        .get("headRefOid")
                        .and_then(Value::as_str)
                        .map(String::from),
                },
            );
        }
    }
    best
}

fn cache_file(state: &Path, host: &str, slug: &str) -> PathBuf {
    let safe = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let name = slug.split('/').map(safe).collect::<Vec<_>>().join("__");
    // github.com keeps the v1 file name so an existing cache carries over.
    let name = if host == "github.com" {
        name
    } else {
        format!("{}__{name}", safe(host))
    };
    state.join("prs").join(format!("{name}.json"))
}

fn read_cache(path: &Path, ttl: Duration, now: SystemTime, any_age: bool) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    let fresh = meta
        .modified()
        .ok()
        .and_then(|m| now.duration_since(m).ok())
        .map(|age| age < ttl)
        .unwrap_or(true);
    if !fresh && !any_age {
        return None;
    }
    // A corrupt cache file is the same as no cache.
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    v.is_array().then_some(v)
}

/// `{head branch: newest PR}` for one repo. Empty when the lookup is off, the remote is not on
/// a configured host, or `gh` fails (one warning, nothing cached). With `offline`, only the
/// cache is read, whatever its age, and the network is never used.
pub fn prs(
    cfg: &Config,
    git: &Git,
    repo: &Repo,
    offline: bool,
    now: SystemTime,
    warnings: &mut Vec<String>,
) -> PrMap {
    if !cfg.pr.lookup {
        return PrMap::new();
    }
    let Some((host, slug)) =
        refs::remote_url(git, &repo.path, &cfg.remote).and_then(|u| parse_remote(&u))
    else {
        return PrMap::new();
    };
    if !cfg.pr.hosts.iter().any(|h| h.to_lowercase() == host) {
        return PrMap::new();
    }
    let cache = cfg.state.as_deref().map(|s| cache_file(s, &host, &slug));
    if let Some(c) = &cache {
        if let Some(rows) = read_cache(c, Duration::from_secs(cfg.pr.ttl_seconds), now, offline) {
            return newest_by_branch(&rows);
        }
    }
    if offline {
        return PrMap::new();
    }
    let target = if host == "github.com" {
        slug.clone()
    } else {
        format!("{host}/{slug}")
    };
    let limit = cfg.pr.limit.to_string();
    let out = exec::run(
        Command::new("gh").args([
            "pr",
            "list",
            "-R",
            target.as_str(),
            "--author",
            cfg.pr.author.as_str(),
            "--state",
            "all",
            "--limit",
            limit.as_str(),
            "--json",
            "number,state,headRefName,headRefOid",
        ]),
        Duration::from_secs(cfg.pr.timeout_seconds.max(1)),
    );
    if !out.ok() {
        let why: String = out.err_text().chars().take(200).collect();
        warnings.push(format!("could not list PRs for {slug}: {why}"));
        return PrMap::new();
    }
    let rows: Value = match serde_json::from_slice(&out.stdout) {
        Ok(v @ Value::Array(_)) => v,
        _ => {
            warnings.push(format!(
                "could not list PRs for {slug}: gh printed something that is not a JSON list"
            ));
            return PrMap::new();
        }
    };
    if let Some(c) = &cache {
        if let Some(dir) = c.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(c, rows.to_string());
    }
    newest_by_branch(&rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_urls() {
        let want = Some((
            "git.example.test".to_string(),
            "example-org/example-repo".to_string(),
        ));
        assert_eq!(
            parse_remote("https://git.example.test/example-org/example-repo.git"),
            want
        );
        assert_eq!(
            parse_remote("https://git.example.test/example-org/example-repo/"),
            want
        );
        assert_eq!(
            parse_remote("git@git.example.test:example-org/example-repo.git"),
            want
        );
        assert_eq!(
            parse_remote("ssh://git@git.example.test:22/example-org/example-repo"),
            want
        );
        assert_eq!(
            parse_remote("https://user:token@Git.Example.Test/example-org/example-repo"),
            want
        );
        assert_eq!(parse_remote("/srv/git/example-repo.git"), None);
        assert_eq!(parse_remote("https://git.example.test/a/b/c"), None);
        assert_eq!(parse_remote(""), None);
    }

    #[test]
    fn the_newest_pr_per_branch_wins() {
        let rows: Value = serde_json::from_str(
            r#"[{"number": 3, "state": "CLOSED", "headRefName": "feature/ACME-1", "headRefOid": "aaa"},
                {"number": 7, "state": "OPEN", "headRefName": "feature/ACME-1", "headRefOid": "bbb"},
                {"number": 5, "state": "MERGED", "headRefName": "fix/x"},
                {"state": "OPEN", "headRefName": "broken"}]"#,
        )
        .unwrap();
        let m = newest_by_branch(&rows);
        assert_eq!(m.len(), 2);
        assert_eq!(
            m["feature/ACME-1"],
            PrInfo {
                number: 7,
                state: "OPEN".into(),
                head: Some("bbb".into())
            }
        );
        assert_eq!(m["fix/x"].short(), "#5 merged");
        assert_eq!(m["fix/x"].head, None);
        assert!(newest_by_branch(&Value::Null).is_empty());
    }

    #[test]
    fn cache_file_names() {
        let s = Path::new("/state");
        assert_eq!(
            cache_file(s, "github.com", "example-org/example-repo"),
            PathBuf::from("/state/prs/example-org__example-repo.json")
        );
        assert_eq!(
            cache_file(s, "git.example.test", "example-org/ex ample"),
            PathBuf::from("/state/prs/git.example.test__example-org__ex_ample.json")
        );
    }

    #[test]
    fn cache_age_and_corruption() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("c.json");
        std::fs::write(&f, "[]").unwrap();
        let now = SystemTime::now();
        let later = now + Duration::from_secs(3600);
        assert!(read_cache(&f, Duration::from_secs(600), now, false).is_some());
        assert!(
            read_cache(&f, Duration::from_secs(600), later, false).is_none(),
            "stale"
        );
        assert!(
            read_cache(&f, Duration::from_secs(600), later, true).is_some(),
            "offline reads any age"
        );
        std::fs::write(&f, "{not json").unwrap();
        assert!(read_cache(&f, Duration::from_secs(600), now, false).is_none());
        std::fs::write(&f, "{}").unwrap();
        assert!(read_cache(&f, Duration::from_secs(600), now, false).is_none());
    }
}
