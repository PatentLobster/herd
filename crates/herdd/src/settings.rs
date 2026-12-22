//! The board's settings for this machine (v1's `/settings`): which repositories the board
//! shows, and board v2's Floor preferences (the last grouping, sort and layout, my order, the
//! pins and the saved views). They live in `HERD_HOME/state/board-settings.json`, written by
//! herdd only, so each machine keeps its own; the page may not keep them in browser storage.
//! They are a view preference of this machine, not herd's state:
//! nothing acts on them, so they stay out of the store and its event log.
//!
//! The repositories are the ones items name (`items.repo`), those of the open PRs the forge
//! read (the PRs screen lists them), plus every hidden one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;

use herd_protocol::types::{
    FloorPrefs, FloorView, SeenPrefs, SettingsRepo, SettingsResult, SettingsSetParams,
};
use herd_protocol::{ErrorBody, ErrorCode, Home, ItemState};
use herd_store::model::ItemFilter;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::Shared;
use crate::wire::{store_error, to_value, Caller};

/// The file, relative to `HERD_HOME`.
pub(crate) const FILE: &str = "state/board-settings.json";
/// The most repositories one list may hide.
const MAX_HIDDEN: usize = 500;
/// The longest repository name taken.
const MAX_REPO: usize = 200;
/// The most tile keys in my order and in the pins, and the longest key.
const MAX_KEYS: usize = 500;
const MAX_KEY: usize = 200;
/// The most saved views, the longest name and the longest filter text.
const MAX_VIEWS: usize = 30;
const MAX_NAME: usize = 60;
const MAX_QUERY: usize = 200;
const GROUPS: &[&str] = &["tab", "plan", "state", "none"];
const SORTS: &[&str] = &["need", "quiet", "name", "pane", "mine"];
const LAYOUTS: &[&str] = &["tiles", "rows", "map"];

/// One writer at a time.
static WRITE: Mutex<()> = Mutex::new(());

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    hidden: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    floor: FloorPrefs,
    #[serde(default, skip_serializing_if = "seen_default")]
    seen: SeenPrefs,
}

fn seen_default(s: &SeenPrefs) -> bool {
    *s == SeenPrefs::default()
}

/// The longest What's new version herd keeps.
const MAX_VERSION: usize = 64;

fn is_default(f: &FloorPrefs) -> bool {
    *f == FloorPrefs::default()
}

fn path(home: &Home) -> PathBuf {
    home.state_dir().join("board-settings.json")
}

/// A repository name the list takes: one line, not blank, at most [`MAX_REPO`] bytes.
fn valid(r: &str) -> bool {
    !r.trim().is_empty() && r.len() <= MAX_REPO && !r.chars().any(char::is_control)
}

/// A short line: not blank when `blank` is false, at most `max` bytes, no control characters.
fn line(v: &str, max: usize, blank: bool) -> bool {
    (blank || !v.trim().is_empty()) && v.len() <= max && !v.chars().any(char::is_control)
}

/// Why the Floor's preferences are refused, or None.
fn floor_error(f: &FloorPrefs) -> Option<String> {
    let one_of = |v: &Option<String>, set: &[&str]| v.as_deref().is_none_or(|v| set.contains(&v));
    if !one_of(&f.group, GROUPS) || !one_of(&f.sort, SORTS) || !one_of(&f.layout, LAYOUTS) {
        return Some(format!(
            "group is one of {GROUPS:?}, sort one of {SORTS:?}, layout one of {LAYOUTS:?}"
        ));
    }
    for keys in [&f.order, &f.pins] {
        if keys.len() > MAX_KEYS || !keys.iter().all(|k| line(k, MAX_KEY, false)) {
            return Some(format!(
                "order and pins hold at most {MAX_KEYS} tile keys of at most {MAX_KEY} bytes"
            ));
        }
    }
    if f.views.len() > MAX_VIEWS {
        return Some(format!("at most {MAX_VIEWS} saved views"));
    }
    for v in &f.views {
        let FloorView {
            name,
            q,
            chip,
            group,
            sort,
            layout,
        } = v;
        if !line(name, MAX_NAME, false)
            || !line(q, MAX_QUERY, true)
            || !chip.as_deref().is_none_or(|c| line(c, MAX_KEY, false))
            || !GROUPS.contains(&group.as_str())
            || !SORTS.contains(&sort.as_str())
            || !LAYOUTS.contains(&layout.as_str())
        {
            return Some(format!(
                "a view has a name of at most {MAX_NAME} bytes, a filter of at most \
                 {MAX_QUERY}, and a known group, sort and layout"
            ));
        }
    }
    None
}

/// Why what the owner has seen is refused, or None.
fn seen_error(s: &SeenPrefs) -> Option<String> {
    match &s.whats_new {
        Some(v) if !line(v, MAX_VERSION, false) => Some(format!(
            "whats_new is one line of at most {MAX_VERSION} bytes, not blank"
        )),
        _ => None,
    }
}

/// The settings on disk; a missing or unreadable file hides nothing and keeps no Floor
/// preferences, and preferences that would be refused now are dropped.
fn load(home: &Home) -> Stored {
    let Ok(text) = std::fs::read_to_string(path(home)) else {
        return Stored::default();
    };
    let stored: Stored = serde_json::from_str(&text).unwrap_or_default();
    let set: BTreeSet<String> = stored
        .hidden
        .into_iter()
        .map(|r| r.trim().to_string())
        .filter(|r| valid(r))
        .collect();
    let floor = if floor_error(&stored.floor).is_none() {
        stored.floor
    } else {
        FloorPrefs::default()
    };
    let seen = if seen_error(&stored.seen).is_none() {
        stored.seen
    } else {
        SeenPrefs::default()
    };
    Stored {
        hidden: set.into_iter().take(MAX_HIDDEN).collect(),
        floor,
        seen,
    }
}

/// Writes the settings: a temporary file next to it, then a rename.
fn save(home: &Home, stored: &Stored) -> std::io::Result<()> {
    let file = path(home);
    let dir = home.state_dir();
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join("board-settings.json.tmp");
    let body = serde_json::to_string_pretty(stored).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, body + "\n")?;
    std::fs::rename(&tmp, &file)
}

async fn result(shared: &Shared, stored: Stored) -> Result<Value, ErrorBody> {
    let Stored {
        hidden,
        floor,
        seen,
    } = stored;
    let items = shared
        .store
        .read(|v| v.items(&ItemFilter::default()))
        .await
        .map_err(store_error)?;
    let mut by: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for i in items {
        let Some(r) = i.repo.filter(|r| valid(r)) else {
            continue;
        };
        let e = by.entry(r).or_default();
        e.0 += 1;
        if !matches!(i.state, ItemState::Done | ItemState::Closed) {
            e.1 += 1;
        }
    }
    // The PRs screen lists the owner's open PRs of repositories no item names yet.
    let prs = shared
        .store
        .read(|v| v.facts(herd_protocol::FactSource::Forge))
        .await
        .map_err(store_error)?;
    for f in prs {
        if f.snapshot.to_value()["state"] != "open" {
            continue;
        }
        if let Some(pr) = herd_forge::PrRef::from_subject(&f.subject) {
            by.entry(pr.repo()).or_default();
        }
    }
    for h in &hidden {
        by.entry(h.clone()).or_default();
    }
    let repos = by
        .into_iter()
        .map(|(repo, (items, open))| SettingsRepo {
            shown: !hidden.contains(&repo),
            repo,
            items,
            open,
        })
        .collect();
    Ok(to_value(&SettingsResult {
        repos,
        hidden,
        floor,
        seen,
        file: FILE.into(),
    }))
}

/// `settings.get`.
pub(crate) async fn get(shared: &Shared) -> Result<Value, ErrorBody> {
    let stored = load(&shared.home);
    result(shared, stored).await
}

/// `settings.set {hidden?, floor?, seen?}`: the owner on the web only. Each one given replaces the
/// stored one; one left out stays.
pub(crate) async fn set(
    shared: &Shared,
    caller: &Caller,
    p: SettingsSetParams,
) -> Result<Value, ErrorBody> {
    if !caller.owner_web() {
        return Err(ErrorBody::new(
            ErrorCode::OwnerRequired,
            "only the owner on the web channel changes the board's settings",
        ));
    }
    if p.hidden.is_none() && p.floor.is_none() && p.seen.is_none() {
        return Err(ErrorBody::bad_param(
            "hidden",
            "give hidden, floor, seen or more than one",
        ));
    }
    if let Some(why) = p.seen.as_ref().and_then(seen_error) {
        return Err(ErrorBody::bad_param("seen", why));
    }
    let hidden = match &p.hidden {
        None => None,
        Some(list) => {
            if list.len() > MAX_HIDDEN {
                return Err(ErrorBody::bad_param(
                    "hidden",
                    format!("at most {MAX_HIDDEN} repositories"),
                ));
            }
            let mut hidden = BTreeSet::new();
            for r in list {
                let r = r.trim();
                if !valid(r) {
                    return Err(ErrorBody::bad_param(
                        "hidden",
                        format!("a repository is one line of at most {MAX_REPO} bytes, not blank"),
                    ));
                }
                hidden.insert(r.to_string());
            }
            Some(hidden.into_iter().collect::<Vec<String>>())
        }
    };
    if let Some(why) = p.floor.as_ref().and_then(floor_error) {
        return Err(ErrorBody::bad_param("floor", why));
    }
    let stored = {
        let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let mut stored = load(&shared.home);
        if let Some(h) = hidden {
            stored.hidden = h;
        }
        if let Some(f) = p.floor {
            stored.floor = f;
        }
        if let Some(s) = p.seen {
            stored.seen = s;
        }
        save(&shared.home, &stored).map_err(|e| {
            ErrorBody::new(ErrorCode::Internal, format!("cannot write {FILE}: {e}"))
        })?;
        stored
    };
    result(shared, stored).await
}
