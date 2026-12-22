//! The store: folders `<root>/<category>/<slug>/` with a `meta.json` each.
//! The folders are the truth; there is no index file. Everything below the root is reached
//! through `paths::Dir`, never through a joined path.

use crate::caller::{self, Caller};
use crate::config::Config;
use crate::error::{Code, Error, Result, Warning};
use crate::meta::{self, Object, Unreadable};
use crate::paths::{self, Dir, Kind, Opened, Refusal, Stat, Want};
use crate::util;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const TRASH: &str = ".trash";
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// How many versions `meta.json` keeps in `versions`. The number in `version` keeps counting.
pub const VERSIONS_KEPT: usize = 50;

/// The name of one artifact: a category and a slug that both pass the read rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub category: String,
    pub slug: String,
}

impl Key {
    pub fn new(category: &str, slug: &str) -> Option<Key> {
        (paths::is_read_name(category) && paths::is_read_name(slug))
            .then(|| Key { category: category.to_string(), slug: slug.to_string() })
    }

    /// From `<category>/<slug>`.
    pub fn parse(path: &str) -> Option<Key> {
        let (c, s) = path.split_once('/')?;
        Key::new(c, s)
    }

    /// `<category>/<slug>`: stable, relative, and the string the URL uses.
    pub fn path(&self) -> String {
        format!("{}/{}", self.category, self.slug)
    }

    /// `<category>__<slug>`, for file names in the state folder and the trash.
    pub fn flat(&self) -> String {
        format!("{}__{}", self.category, self.slug)
    }
}

#[derive(Debug, Clone)]
pub struct Artifact {
    pub key: Key,
    /// `meta.json` as stored, unknown keys included.
    pub meta: Object,
    pub has_index: bool,
}

impl Artifact {
    pub fn title(&self) -> &str {
        meta::text(&self.meta, "title").unwrap_or("")
    }

    pub fn description(&self) -> &str {
        meta::text(&self.meta, "description").unwrap_or("")
    }

    pub fn updated(&self) -> &str {
        meta::text(&self.meta, "updated").unwrap_or("")
    }

    pub fn created(&self) -> &str {
        meta::text(&self.meta, "created").unwrap_or("")
    }

    /// `updated`, else `created`: what listings sort by.
    pub fn sort_time(&self) -> &str {
        let u = self.updated();
        if u.is_empty() {
            self.created()
        } else {
            u
        }
    }

    /// `links`, plus a v1 file's `claude_url` read as the link `claude.ai`.
    pub fn links(&self) -> Object {
        let mut links = match self.meta.get("links") {
            Some(Value::Object(m)) => m.clone(),
            _ => Object::new(),
        };
        if let Some(url) = meta::text(&self.meta, "claude_url") {
            if !links.contains_key("claude.ai") {
                links.insert("claude.ai".into(), json!(url));
            }
        }
        links
    }

    pub fn sessions(&self) -> &[Value] {
        self.meta.get("sessions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The number of the latest version: 0 for an artifact made before versions were recorded.
    pub fn version(&self) -> u64 {
        version_of(&self.meta)
    }

    /// Who made the latest version: its entry in `versions` (`n`, `at`, `op`, and `harness`,
    /// `session` and `herd` when known). None before versions were recorded.
    pub fn author(&self) -> Option<&Object> {
        latest_version(&self.meta)
    }

    /// The id `new` gave this artifact: 16 hex digits, made once with it and never reused. An
    /// artifact made again under the same name gets another. None for one made before ids
    /// were recorded, or with a value that is not such an id.
    pub fn id(&self) -> Option<&str> {
        meta::text(&self.meta, "id").filter(|id| is_artifact_id(id))
    }

    /// Whether one of `ids` made this artifact: as a session's `id` or as its `herd` value.
    pub fn made_by(&self, ids: &[&str]) -> bool {
        let hit = |v: Option<&Value>| v.and_then(Value::as_str).is_some_and(|s| ids.contains(&s));
        self.sessions().iter().any(|s| hit(s.get("id")) || hit(s.get("herd")))
            || hit(self.meta.get("session").and_then(|s| s.get("id")))
    }

    /// The line `ls` prints: date, path padded to 55, title. Control characters in the
    /// title (a v1 file or a hand-edited one can hold them) are shown escaped, so a title cannot
    /// rewrite the terminal.
    pub fn line(&self) -> String {
        let date: String = self.updated().chars().take(10).collect();
        let line = format!("{}  {:<55} {}", printable(&date), self.key.path(), printable(self.title()));
        match self.version() {
            0 => line,
            n => {
                let by = self.author().map(by_words).unwrap_or_default();
                let by = if by.is_empty() { String::new() } else { format!(" by {}", printable(&by)) };
                format!("{line}  [v{n}{by}]")
            }
        }
    }

    /// `QUERY` of `ls`: a case-insensitive substring of the line or of the description.
    pub fn matches(&self, query: &str) -> bool {
        let q = query.to_lowercase();
        self.line().to_lowercase().contains(&q) || self.description().to_lowercase().contains(&q)
    }
}

/// `text` with every control character written as `\u{..}`.
pub fn printable(text: &str) -> String {
    if !text.chars().any(char::is_control) {
        return text.to_string();
    }
    text.chars().map(|c| if c.is_control() { c.escape_unicode().to_string() } else { c.to_string() }).collect()
}

/// An artifact folder whose `meta.json` could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct Listing {
    /// Newest first.
    pub artifacts: Vec<Artifact>,
    pub skipped: Vec<Skipped>,
}

/// One row of the answer to "what did this session make" (wire.md section 12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub path: String,
    pub title: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct NewRequest {
    pub category: String,
    pub slug: String,
    pub title: String,
    pub description: Option<String>,
    pub force: bool,
    /// `--if-match` of `add`: refuse unless the artifact exists at this version.
    pub if_match: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct Update {
    pub title: Option<String>,
    pub description: Option<String>,
    /// `(label, url)` pairs for `links`.
    pub links: Vec<(String, String)>,
    /// `--if-match` of `touch`: refuse unless the artifact is at this version.
    pub if_match: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Created {
    pub key: Key,
    /// False when the artifact was already there.
    pub created: bool,
    /// The version this command recorded.
    pub version: u64,
}

#[derive(Debug, Clone)]
pub struct Recorded {
    pub key: Key,
    pub updated: String,
    /// The version this command recorded.
    pub version: u64,
}

#[derive(Debug, Clone)]
pub struct Added {
    pub key: Key,
    pub created: bool,
    pub updated: String,
    /// Names relative to the artifact folder, as written.
    pub copied: Vec<String>,
    pub bytes: u64,
    /// The version this command recorded.
    pub version: u64,
}

/// Files, bytes and the largest file of a folder (dot names left out).
#[derive(Debug, Clone, Copy, Default)]
pub struct Weight {
    pub files: u64,
    pub bytes: u64,
    pub largest: u64,
}

struct Cached {
    stat: Stat,
    parsed: std::result::Result<Object, String>,
}

struct Inner {
    cfg: Config,
    cache: Mutex<HashMap<Key, Cached>>,
}

/// A handle on the store. Cheap to clone; clones share the cache of parsed `meta.json` files.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

/// One file `add` will copy.
struct Planned {
    /// A file given directly, or the top folder of a folder source.
    top: PathBuf,
    /// Parts below `top` for a folder source; empty for a file source.
    below: Vec<String>,
    dest: Vec<String>,
    size: u64,
}

fn refusal_error(r: Refusal, what: &str) -> Error {
    match r {
        Refusal::NotFound | Refusal::NotRegular => Error::new(Code::NotFound, format!("no such artifact: {what}")),
        Refusal::Symlink => Error::new(
            Code::Symlink,
            format!("a symbolic link is in the way at {what}; links below the store root are never followed"),
        ),
        Refusal::BadName => Error::new(Code::OutsideRoot, format!("not an artifact folder under the root: {what}")),
        Refusal::Io(e) => Error::io(what, &e),
    }
}

impl Store {
    /// Nothing is touched on disk: the root is opened by the call that needs it.
    pub fn open(cfg: &Config) -> Result<Store> {
        Ok(Store { inner: Arc::new(Inner { cfg: cfg.clone(), cache: Mutex::new(HashMap::new()) }) })
    }

    pub fn config(&self) -> &Config {
        &self.inner.cfg
    }

    /// The open root and its resolved path, or `None` when the folder does not exist yet. The
    /// root itself may be a link; it is resolved here, once per call.
    pub fn root(&self) -> Result<Option<(Dir, PathBuf)>> {
        let configured = &self.inner.cfg.root;
        let real = match std::fs::canonicalize(configured) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(Error::new(
                    Code::Unverified,
                    format!("cannot resolve the store root {}: {e}", configured.display()),
                ))
            }
        };
        let dir = Dir::open_path(&real)
            .map_err(|e| Error::new(Code::Unverified, format!("cannot open the store root {}: {e}", real.display())))?;
        Ok(Some((dir, real)))
    }

    /// The root, made with its parents when it is missing.
    pub fn ensure_root(&self) -> Result<(Dir, PathBuf)> {
        let configured = &self.inner.cfg.root;
        std::fs::create_dir_all(configured)
            .map_err(|e| Error::io(format!("cannot create the store root {}", configured.display()), &e))?;
        self.root()?.ok_or_else(|| Error::new(Code::Unverified, "the store root vanished while it was being opened"))
    }

    /// `http://localhost:<port>/a/<category>/<slug>/`.
    pub fn url(&self, key: &Key) -> String {
        format!("{}/a/{}/{}/", self.inner.cfg.base_url(), key.category, key.slug)
    }

    /// The folder of `key` as a path, for printing. Not used to open anything.
    pub fn dir_path(&self, key: &Key) -> PathBuf {
        let root = std::fs::canonicalize(&self.inner.cfg.root).unwrap_or_else(|_| self.inner.cfg.root.clone());
        root.join(&key.category).join(&key.slug)
    }

    /// Open the folder of `key` (and its category folder) without following a link.
    pub fn open_artifact(&self, key: &Key) -> Result<(Dir, Dir)> {
        let what = key.path();
        let Some((root, _)) = self.root()? else {
            return Err(Error::new(Code::NotFound, format!("no such artifact: {what}")));
        };
        let category = root.open_dir(&key.category).map_err(|r| refusal_error(r, &what))?;
        let dir = category.open_dir(&key.slug).map_err(|r| refusal_error(r, &what))?;
        Ok((dir, category))
    }

    fn load(&self, dir: &Dir, key: &Key) -> std::result::Result<Object, Unreadable> {
        let (file, stat) = meta::open(dir)?;
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(key) {
            if hit.stat == stat {
                return hit.parsed.clone().map_err(Unreadable::NotJson);
            }
        }
        let parsed = meta::parse(file, &stat, self.inner.cfg.limits.meta_bytes);
        let keep = match &parsed {
            Ok(m) => Ok(m.clone()),
            Err(e) => Err(e.reason()),
        };
        cache.insert(key.clone(), Cached { stat, parsed: keep });
        parsed
    }

    /// Every artifact, newest first, and the folders whose `meta.json` could not be read.
    /// A folder without `meta.json` is not listed. A long-running process reads a
    /// file again only when its size, time or inode changed.
    pub fn list(&self) -> Result<Listing> {
        let mut out = Listing::default();
        let Some((root, real)) = self.root()? else {
            return Ok(out);
        };
        let mut seen = HashSet::new();
        let names = root.names().map_err(|e| Error::io(format!("cannot read {}", real.display()), &e))?;
        for category in names.iter().filter(|n| paths::is_read_name(n)) {
            let Ok(cdir) = root.open_dir(category) else { continue };
            for slug in cdir.names().unwrap_or_default().iter().filter(|n| paths::is_read_name(n)) {
                let Ok(adir) = cdir.open_dir(slug) else { continue };
                let key = Key { category: category.clone(), slug: slug.clone() };
                match self.load(&adir, &key) {
                    Ok(meta) => {
                        let has_index = matches!(adir.stat("index.html"), Ok(Some(s)) if s.kind == Kind::File);
                        seen.insert(key.clone());
                        out.artifacts.push(Artifact { key, meta, has_index });
                    }
                    Err(Unreadable::Missing) => {}
                    Err(e) => {
                        seen.insert(key.clone());
                        // A cached failure comes back as NotJson carrying the first reason.
                        let reason = match e {
                            Unreadable::NotJson(r) if !r.starts_with("meta.json") => {
                                format!("meta.json is not JSON: {r}")
                            }
                            Unreadable::NotJson(r) => r,
                            other => other.reason(),
                        };
                        out.skipped.push(Skipped { path: key.path(), reason });
                    }
                }
            }
        }
        self.inner.cache.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| seen.contains(k));
        out.artifacts.sort_by(|a, b| b.sort_time().cmp(a.sort_time()).then_with(|| a.key.cmp(&b.key)));
        Ok(out)
    }

    /// One artifact with its `meta.json`.
    pub fn get(&self, key: &Key) -> Result<Artifact> {
        let (dir, _) = self.open_artifact(key)?;
        let meta = meta::read(&dir, self.inner.cfg.limits.meta_bytes).map_err(|e| e.into_error(&key.path()))?;
        let has_index = matches!(dir.stat("index.html"), Ok(Some(s)) if s.kind == Kind::File);
        Ok(Artifact { key: key.clone(), meta, has_index })
    }

    /// What the sessions `ids` made: every artifact whose `sessions[]` holds one of them, as an
    /// `id` or as `herd`. The one call of wire.md section 12.
    pub fn made_by<S: AsRef<str>>(&self, ids: &[S]) -> Result<Vec<Made>> {
        let ids: Vec<&str> = ids.iter().map(AsRef::as_ref).filter(|s| !s.is_empty()).collect();
        Ok(self
            .list()?
            .artifacts
            .iter()
            .filter(|a| a.made_by(&ids))
            .map(|a| Made { path: a.key.path(), title: a.title().to_string(), updated_at: a.updated().to_string() })
            .collect())
    }

    /// Turn a `DIR` argument into a key: absolute, or relative to the working
    /// directory when that folder has a `meta.json`, or relative to the root. It must be
    /// exactly two levels below the root, else exit 5.
    pub fn resolve(&self, arg: &str) -> Result<Key> {
        let cfg = &self.inner.cfg;
        let outside = || {
            Error::new(Code::OutsideRoot, format!("not an artifact folder under the store root: {arg}"))
                .hint("an artifact is <root>/<category>/<slug>")
        };
        if arg.is_empty() {
            return Err(outside());
        }
        let real_root = self.root()?.map(|(_, p)| p);
        let given = crate::config::expand(arg, &cfg.home);
        let abs = if given.is_absolute() {
            given
        } else {
            let cwd = std::env::current_dir().map_err(|e| Error::io("cannot read the working directory", &e))?;
            let here = cwd.join(&given);
            if here.join(meta::FILE).exists() {
                here
            } else {
                cfg.root.join(&given)
            }
        };
        let to_key = |parts: Vec<String>| match parts.as_slice() {
            [c, s] => Key::new(c, s).ok_or_else(outside),
            _ => Err(outside()),
        };
        // Named below the root as written: use those names, so a link in their place is refused
        // by the open that follows instead of being resolved here.
        let lexical = paths::normalize(&abs);
        for base in [Some(&cfg.root), real_root.as_ref()].into_iter().flatten() {
            if let Some(parts) = paths::parts_below(&lexical, base) {
                return to_key(parts);
            }
        }
        // Reached some other way (a working directory behind a link): resolve it.
        match (std::fs::canonicalize(&abs), real_root) {
            (Ok(real), Some(root)) => paths::parts_below(&real, &root).map_or_else(|| Err(outside()), to_key),
            _ => Err(outside()),
        }
    }

    /// The key `new` makes from a request: the category lower-cased and checked against the
    /// create rule and `store.categories`, the slug made by v1's rule.
    fn new_key(&self, req: &NewRequest) -> Result<Key> {
        let cfg = &self.inner.cfg;
        let category = req.category.to_lowercase();
        if !paths::is_create_name(&category) {
            return Err(Error::new(
                Code::NameNotAllowed,
                format!("category {:?} must match [a-z0-9][a-z0-9-]{{0,59}}", req.category),
            ));
        }
        if !cfg.categories.contains(&category) && !req.force && !cfg.other_categories {
            return Err(Error::new(
                Code::CategoryNotAllowed,
                format!("category must be one of {}", cfg.categories.join(", ")),
            )
            .hint("pass --force, or set store.other_categories"));
        }
        Ok(Key { category, slug: paths::slugify(&req.slug) })
    }

    /// The artifact's lock. Its name is lower-cased, so two spellings of one folder on a disk
    /// that ignores case take the same lock.
    fn lock(&self, key: &Key) -> Result<meta::Lock> {
        meta::lock(&self.inner.cfg.state, &key.flat().to_lowercase(), LOCK_WAIT)
    }

    /// Open the folder of `key` and learn the spelling the disk has for it. On a disk that
    /// ignores case, `docs/readme` opens a folder made as `Docs/ReadMe`; the output, the log and
    /// the trash then say `Docs/ReadMe`, the name `ls` shows.
    fn open_real(&self, key: &Key) -> Result<(Dir, Dir, Key)> {
        let what = key.path();
        let Some((root, _)) = self.root()? else {
            return Err(Error::new(Code::NotFound, format!("no such artifact: {what}")));
        };
        let category = root.open_dir(&key.category).map_err(|r| refusal_error(r, &what))?;
        let dir = category.open_dir(&key.slug).map_err(|r| refusal_error(r, &what))?;
        let real =
            Key::new(&real_name(&root, &key.category), &real_name(&category, &key.slug)).unwrap_or_else(|| key.clone());
        Ok((dir, category, real))
    }

    /// `new`: make the folder and `meta.json`, or update the title of one that is
    /// already there.
    pub fn create(&self, req: &NewRequest, who: &Caller) -> Result<Created> {
        let key = self.new_key(req)?;
        let _lock = self.lock(&key)?;
        self.create_locked(req, &key, who, true)
    }

    /// `create` for a caller that already holds the lock of `key`. `version`: record a new
    /// version (`new`); `add` records its own once its files are in place.
    fn create_locked(&self, req: &NewRequest, key: &Key, who: &Caller, version: bool) -> Result<Created> {
        let cfg = &self.inner.cfg;
        let what = key.path();
        let (root, _) = self.ensure_root()?;
        root.mkdir(&key.category).map_err(|e| Error::io(format!("cannot create {}", key.category), &e))?;
        let cdir = root.open_dir(&key.category).map_err(|r| refusal_error(r, &what))?;
        cdir.mkdir(&key.slug).map_err(|e| Error::io(format!("cannot create {what}"), &e))?;
        let (dir, _, key) = self.open_real(key)?;
        let now = util::now_iso();
        let (mut meta, created) = match meta::read(&dir, cfg.limits.meta_bytes) {
            Ok(existing) => (existing, false),
            Err(Unreadable::Missing) => {
                let mut m = Object::new();
                m.insert("title".into(), json!(req.title));
                m.insert("description".into(), json!(req.description.clone().unwrap_or_default()));
                m.insert("category".into(), json!(key.category));
                m.insert("id".into(), json!(new_artifact_id()?));
                m.insert("created".into(), json!(now));
                m.insert("updated".into(), json!(now));
                m.insert("harness".into(), json!(who.harness));
                m.insert("source".into(), json!("local"));
                m.insert("claude_url".into(), Value::Null);
                m.insert("links".into(), json!({}));
                m.insert("session".into(), session_value(cfg, who).unwrap_or(Value::Null));
                m.insert("sessions".into(), json!([]));
                note_session(&mut m, who, "created", &now);
                (m, true)
            }
            Err(e) => return Err(e.into_error(&what)),
        };
        if !req.title.is_empty() {
            meta.insert("title".into(), json!(req.title));
        }
        if let Some(d) = req.description.as_deref().filter(|d| !d.is_empty()) {
            meta.insert("description".into(), json!(d));
        }
        let version = if version { note_version(&mut meta, who, "new", &now) } else { version_of(&meta) };
        meta::write(&dir, &meta).map_err(|e| Error::io(format!("cannot write {what}/meta.json"), &e))?;
        self.log("new", &key, meta::text(&meta, "title"), who, json!({"created": created, "version": version}));
        Ok(Created { key, created, version })
    }

    /// `touch`: set `updated`, note the caller's session, change the keys named in
    /// `update`. `op` is the word for the log line. The returned key has the disk's spelling.
    pub fn record(&self, key: &Key, update: &Update, who: &Caller, op: &str) -> Result<Recorded> {
        // A missing artifact is reported before a lock file is made for it.
        self.open_artifact(key)?;
        let _lock = self.lock(key)?;
        self.record_locked(key, update, who, op)
    }

    /// `record` for a caller that already holds the lock of `key`.
    fn record_locked(&self, key: &Key, update: &Update, who: &Caller, op: &str) -> Result<Recorded> {
        let cfg = &self.inner.cfg;
        let (dir, _, key) = self.open_real(key)?;
        let what = key.path();
        let mut meta = meta::read(&dir, cfg.limits.meta_bytes).map_err(|e| e.into_error(&what))?;
        check_if_match(&meta, update.if_match, &key, "nothing was recorded")?;
        let now = util::now_iso();
        meta.insert("updated".into(), json!(now));
        note_session(&mut meta, who, "updated", &now);
        let empty = meta.get("session").is_none_or(|s| s.is_null() || s == &json!({}) || s == &json!(""));
        if empty {
            if let Some(s) = session_value(cfg, who) {
                meta.insert("session".into(), s);
            }
        }
        if let Some(t) = update.title.as_deref().filter(|t| !t.is_empty()) {
            meta.insert("title".into(), json!(t));
        }
        if let Some(d) = update.description.as_deref().filter(|d| !d.is_empty()) {
            meta.insert("description".into(), json!(d));
        }
        for (label, url) in &update.links {
            if !matches!(meta.get("links"), Some(Value::Object(_))) {
                meta.insert("links".into(), json!({}));
            }
            if let Some(Value::Object(links)) = meta.get_mut("links") {
                links.insert(label.clone(), json!(url));
            }
            if label == "claude.ai" {
                meta.insert("claude_url".into(), json!(url));
            }
        }
        let version = note_version(&mut meta, who, op, &now);
        meta::write(&dir, &meta).map_err(|e| Error::io(format!("cannot write {what}/meta.json"), &e))?;
        self.log(op, &key, meta::text(&meta, "title"), who, json!({"version": version}));
        Ok(Recorded { key, updated: now, version })
    }

    /// `add`: copy files into an artifact, creating it when needed, and
    /// record the update.
    ///
    /// - Everything is looked at before the first byte is written: the sources, the limits,
    ///   names that would land on one file, and what is in the way in the artifact folder.
    /// - The artifact's lock is held from the first look to the last write, so two `add`s to
    ///   one name take turns and the folder ends with one set of files, never a blend.
    /// - The files are first written under temporary names beside their places, and only when
    ///   every one is complete are they renamed into place, one rename each. A run that is
    ///   killed while copying leaves the old files served and temporary dot files behind, which
    ///   are never served, never committed, and removed by the next `add` to that artifact.
    pub fn add(
        &self,
        req: &NewRequest,
        sources: &[PathBuf],
        who: &Caller,
        warnings: &mut Vec<Warning>,
    ) -> Result<Added> {
        let cfg = &self.inner.cfg;
        if sources.is_empty() {
            return Err(Error::usage("add needs at least one source file or folder"));
        }
        let plan = plan_add(sources, &cfg.limits, warnings)?;
        // The name rules and the category list apply only when `add` creates the artifact.
        let requested = match Key::new(&req.category.to_lowercase(), &paths::slugify(&req.slug)) {
            Some(k) => k,
            None => self.new_key(req)?,
        };
        let _lock = self.lock(&requested)?;
        let existing = self.open_artifact(&requested).ok();
        let exists = existing.as_ref().is_some_and(|(d, _)| matches!(d.stat(meta::FILE), Ok(Some(_))));
        if !exists && req.title.is_empty() {
            return Err(Error::usage("--title is required when add creates the artifact"));
        }
        if let Some(want) = req.if_match {
            match &existing {
                Some((dir, _)) if exists => {
                    let meta = meta::read(dir, cfg.limits.meta_bytes).map_err(|e| e.into_error(&requested.path()))?;
                    check_if_match(&meta, Some(want), &requested, "nothing was copied")?;
                }
                _ => {
                    return Err(Error::new(
                        Code::NotFound,
                        format!("no such artifact: {} (--if-match {want} needs one)", requested.path()),
                    )
                    .hint("nothing was copied; leave out --if-match to create it"))
                }
            }
        }
        if let Some((dir, _)) = &existing {
            check_destinations(dir, &plan)?;
        }
        let made = if exists {
            Created { key: requested.clone(), created: false, version: 0 }
        } else {
            let key = self.new_key(req)?;
            self.create_locked(req, &key, who, false)?
        };
        let (dir, _, key) = self.open_real(&made.key)?;
        sweep_stale_temps(&dir);
        let staged = stage(&dir, &plan, cfg)?;
        let (copied, bytes) = put_in_place(&dir, &staged, || test_pause(cfg))?;
        // `--if-match` was checked above, under the same lock.
        let update = Update {
            title: exists.then(|| req.title.clone()),
            description: req.description.clone(),
            links: Vec::new(),
            if_match: None,
        };
        let rec = self.record_locked(&key, &update, who, "add")?;
        Ok(Added { key: rec.key, created: made.created, updated: rec.updated, copied, bytes, version: rec.version })
    }

    /// `rm`: one rename into `<root>/.trash/`. Returns the artifact's key
    /// as the disk spells it and the new place, relative to the root. Nothing is deleted.
    pub fn trash(&self, key: &Key, reason: Option<&str>, who: &Caller) -> Result<(Key, String)> {
        self.open_artifact(key)?;
        let _lock = self.lock(key)?;
        let (_, category, key) = self.open_real(key)?;
        let what = key.path();
        let Some((root, _)) = self.root()? else {
            return Err(Error::new(Code::NotFound, format!("no such artifact: {what}")));
        };
        root.mkdir(TRASH).map_err(|e| Error::io("cannot create the trash folder", &e))?;
        let trash = root.open_dir(TRASH).map_err(|r| refusal_error(r, TRASH))?;
        // The name carries the second; a second `rm` of the same name waits for the next one.
        let mut name = String::new();
        for attempt in 0..4 {
            name = format!("{}-{}", util::compact(util::unix_now()), key.flat());
            match trash.stat(&name) {
                Ok(None) => break,
                _ if attempt == 3 => {
                    return Err(Error::new(Code::Conflict, format!("{TRASH}/{name} is already there")))
                }
                _ => std::thread::sleep(Duration::from_millis(400)),
            }
        }
        category
            .rename(&key.slug, &trash, &name)
            .map_err(|e| Error::io(format!("cannot move {what} to the trash"), &e))?;
        let place = format!("{TRASH}/{name}");
        self.log("rm", &key, None, who, json!({"trash": place, "reason": reason}));
        Ok((key, place))
    }

    /// `restore`: rename the newest trashed folder of `key` back. A trashed folder whose name
    /// matches exactly wins; else one that matches without ASCII case, which comes back with the
    /// spelling it had. Exit 7 when the place is taken, exit 6 when the trash has none.
    pub fn restore(&self, key: &Key, who: &Caller) -> Result<(Key, String)> {
        let what = key.path();
        let none = || Error::new(Code::NotFound, format!("nothing in the trash for {what}"));
        let Some((root, _)) = self.root()? else { return Err(none()) };
        let trash = match root.open_dir(TRASH) {
            Ok(d) => d,
            Err(Refusal::NotFound) => return Err(none()),
            Err(r) => return Err(refusal_error(r, TRASH)),
        };
        let suffix = format!("-{}", key.flat());
        let names = trash.names().map_err(|e| Error::io("cannot read the trash folder", &e))?;
        let ours: Vec<&String> = names
            .iter()
            .filter(|n| n.len() == 16 + suffix.len() && n.is_char_boundary(16))
            .filter(|n| n[..16].bytes().all(|b| b.is_ascii_digit() || b == b'T' || b == b'Z'))
            .filter(|n| n[16..].eq_ignore_ascii_case(&suffix))
            .collect();
        let newest =
            ours.iter().filter(|n| n[16..] == suffix).max().or_else(|| ours.iter().max()).copied().ok_or_else(none)?;
        // The trash name carries the spelling; it has the same length as the one asked for.
        let flat = &newest[17..];
        let c = key.category.len();
        let key = Key::new(&flat[..c], &flat[c + 2..]).unwrap_or_else(|| key.clone());
        let what = key.path();
        let _lock = self.lock(&key)?;
        root.mkdir(&key.category).map_err(|e| Error::io(format!("cannot create {}", key.category), &e))?;
        let category = root.open_dir(&key.category).map_err(|r| refusal_error(r, &what))?;
        match category.stat(&key.slug) {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Err(Error::new(Code::Conflict, format!("{what} exists; restore will not replace it"))
                    .hint("move the existing artifact away with `artifacts rm` first"))
            }
            Err(e) => return Err(Error::io(&what, &e)),
        }
        trash.rename(newest, &category, &key.slug).map_err(|e| Error::io(format!("cannot restore {what}"), &e))?;
        let place = format!("{TRASH}/{newest}");
        self.log("restore", &key, None, who, json!({"trash": place}));
        Ok((key, place))
    }

    /// 16 random hex digits that name this store, made once in the state folder. `/_/id`
    /// prints it, so `check` and `doctor` can tell this server from something else on the port.
    pub fn store_id(&self) -> Result<String> {
        let path = self.inner.cfg.state.join("store-id");
        let read = |p: &Path| {
            std::fs::read_to_string(p)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        if let Some(id) = read(&path) {
            return Ok(id);
        }
        std::fs::create_dir_all(&self.inner.cfg.state)
            .map_err(|e| Error::io(format!("cannot create {}", self.inner.cfg.state.display()), &e))?;
        let id = util::hex(&util::random_bytes::<8>().map_err(|e| Error::io("no random bytes", &e))?);
        let made = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut f| f.write_all(format!("{id}\n").as_bytes()));
        match made {
            Ok(()) => Ok(id),
            // Another process made it first, or an unusable file is there: read again.
            Err(e) => read(&path).ok_or_else(|| Error::io(format!("cannot write {}", path.display()), &e)),
        }
    }

    /// How much an artifact folder holds, for the warning of `touch` and for `doctor`.
    pub fn weight(&self, key: &Key) -> Result<Weight> {
        let (dir, _) = self.open_artifact(key)?;
        let mut w = Weight::default();
        weigh(&dir, &mut w, 0);
        Ok(w)
    }

    /// The limit of `add` that `w` is past, in words, if any.
    pub fn over_limit(&self, w: &Weight) -> Option<String> {
        let l = &self.inner.cfg.limits;
        if w.files > l.add_files {
            Some(format!("{} files, over limits.add_files ({})", w.files, l.add_files))
        } else if w.bytes > l.add_total_bytes {
            Some(format!("{} bytes, over limits.add_total_bytes ({})", w.bytes, l.add_total_bytes))
        } else if w.largest > l.add_file_bytes {
            Some(format!("a file of {} bytes, over limits.add_file_bytes ({})", w.largest, l.add_file_bytes))
        } else {
            None
        }
    }

    fn log(&self, op: &str, key: &Key, title: Option<&str>, who: &Caller, extra: Value) {
        let mut entry = json!({
            "ts": util::now_iso(), "op": op, "path": key.path(), "title": title,
            "harness": who.harness, "session": who.id, "herd": who.herd,
        });
        if let (Value::Object(e), Value::Object(x)) = (&mut entry, extra) {
            e.extend(x);
        }
        // The log is for other programs to follow; failing to write it never fails a publish.
        let _ = crate::log::append(&self.inner.cfg.state, &entry);
    }
}

fn weigh(dir: &Dir, w: &mut Weight, depth: u32) {
    if depth > 64 {
        return;
    }
    for name in dir.names().unwrap_or_default().iter().filter(|n| !n.starts_with('.')) {
        match dir.stat(name) {
            Ok(Some(s)) if s.kind == Kind::File => {
                w.files += 1;
                w.bytes += s.size;
                w.largest = w.largest.max(s.size);
            }
            Ok(Some(s)) if s.kind == Kind::Dir => {
                if let Ok(sub) = dir.open_dir(name) {
                    weigh(&sub, w, depth + 1);
                }
            }
            _ => {}
        }
    }
}

/// `session` of `meta.json`: the first session that published. `None` without an id.
fn session_value(cfg: &Config, who: &Caller) -> Option<Value> {
    let id = who.id.as_deref()?;
    let mut s = Object::new();
    s.insert("id".into(), json!(id));
    if let Some(cwd) = who.cwd.as_deref() {
        s.insert("cwd".into(), json!(cwd));
    }
    s.insert("confidence".into(), json!("published"));
    if let Some(cwd) = who.cwd.as_deref() {
        s.insert("resume".into(), caller::resume(cfg, who.harness.as_deref(), id, cwd));
    }
    Some(Value::Object(s))
}

/// Add the caller to `sessions[]`, or add `evidence` to its entry. An entry is matched by
/// `id`, else by `herd`; one that gains a harness id later keeps its `herd` value.
fn note_session(meta: &mut Object, who: &Caller, evidence: &str, now: &str) {
    if who.id.is_none() && who.herd.is_none() {
        return;
    }
    if !meta.contains_key("sessions") {
        meta.insert("sessions".into(), json!([]));
    }
    let Some(Value::Array(sessions)) = meta.get_mut("sessions") else {
        return;
    };
    let same = |entry: &Value, key: &str, want: &Option<String>| {
        want.as_deref().is_some_and(|w| entry.get(key).and_then(Value::as_str) == Some(w))
    };
    let at = sessions
        .iter()
        .position(|e| same(e, "id", &who.id))
        .or_else(|| sessions.iter().position(|e| same(e, "herd", &who.herd)));
    let fields = [("id", &who.id), ("harness", &who.harness), ("herd", &who.herd), ("pane", &who.pane)];
    match at.and_then(|i| sessions[i].as_object_mut()) {
        Some(entry) => {
            for (k, v) in fields {
                if let Some(v) = v {
                    if entry.get(k).is_none_or(Value::is_null) {
                        entry.insert(k.into(), json!(v));
                    }
                }
            }
            match entry.get_mut("evidence") {
                Some(Value::Array(ev)) => {
                    if !ev.iter().any(|x| x == evidence) {
                        ev.push(json!(evidence));
                    }
                }
                _ => {
                    entry.insert("evidence".into(), json!([evidence]));
                }
            }
        }
        None => {
            let mut entry = Object::new();
            for (k, v) in fields {
                if let Some(v) = v {
                    entry.insert(k.into(), json!(v));
                }
            }
            if let Some(cwd) = &who.cwd {
                entry.insert("cwd".into(), json!(cwd));
            }
            entry.insert("first_seen".into(), json!(now));
            entry.insert("evidence".into(), json!([evidence]));
            sessions.push(Value::Object(entry));
        }
    }
}

/// A fresh artifact id: 16 random lower-case hex digits.
fn new_artifact_id() -> Result<String> {
    Ok(util::hex(&util::random_bytes::<8>().map_err(|e| Error::io("no random bytes", &e))?))
}

/// Whether `id` is an artifact id as [`new_artifact_id`] makes one, and so safe in a file name.
pub fn is_artifact_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn version_of(meta: &Object) -> u64 {
    meta.get("version").and_then(Value::as_u64).unwrap_or(0)
}

fn latest_version(meta: &Object) -> Option<&Object> {
    meta.get("versions").and_then(Value::as_array).and_then(|v| v.last()).and_then(Value::as_object)
}

/// `claude 0b5c1a2f`: the harness and the first 8 characters of the session of a `versions`
/// entry, as `ls` shows the author.
pub fn by_words(entry: &Object) -> String {
    let harness = meta::text(entry, "harness").unwrap_or("");
    let short: String =
        meta::text(entry, "session").or_else(|| meta::text(entry, "herd")).unwrap_or("").chars().take(8).collect();
    [harness, short.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Record a new version: `version` goes up by one and `versions` gains who made it. `versions`
/// keeps the last [`VERSIONS_KEPT`]. Returns the new number.
fn note_version(meta: &mut Object, who: &Caller, op: &str, now: &str) -> u64 {
    let n = version_of(meta) + 1;
    meta.insert("version".into(), json!(n));
    let mut entry = Object::new();
    entry.insert("n".into(), json!(n));
    entry.insert("at".into(), json!(now));
    entry.insert("op".into(), json!(op));
    for (k, v) in [("harness", &who.harness), ("session", &who.id), ("herd", &who.herd)] {
        if let Some(v) = v {
            entry.insert(k.into(), json!(v));
        }
    }
    if !matches!(meta.get("versions"), Some(Value::Array(_))) {
        meta.insert("versions".into(), json!([]));
    }
    if let Some(Value::Array(list)) = meta.get_mut("versions") {
        list.push(Value::Object(entry));
        let extra = list.len().saturating_sub(VERSIONS_KEPT);
        list.drain(..extra);
    }
    n
}

/// `--if-match`: the artifact must still be at `want`, else exit 7 (`stale`) saying who moved
/// it on. `undone` says what the refusal left as it was.
fn check_if_match(meta: &Object, want: Option<u64>, key: &Key, undone: &str) -> Result<()> {
    let Some(want) = want else { return Ok(()) };
    let have = version_of(meta);
    if have == want {
        return Ok(());
    }
    let by = latest_version(meta)
        .map(|e| {
            let who = by_words(e);
            let at = meta::text(e, "at").unwrap_or("");
            match (who.is_empty(), at.is_empty()) {
                (false, false) => format!(" (by {} at {})", printable(&who), printable(at)),
                (false, true) => format!(" (by {})", printable(&who)),
                (true, false) => format!(" (at {})", printable(at)),
                (true, true) => String::new(),
            }
        })
        .unwrap_or_default();
    Err(Error::new(
        Code::Stale,
        format!("{} is at version {have}{by}, not {want}: it changed after you read it", key.path()),
    )
    .hint(format!("{undone}; look at the folder again, redo your change on top of it, then pass --if-match {have}")))
}

/// The spelling the disk has for `name` in `dir`: `name` itself when an entry has exactly that
/// name, else the entry that matches it without ASCII case (a disk that ignores case).
fn real_name(dir: &Dir, name: &str) -> String {
    let names = dir.names().unwrap_or_default();
    if names.iter().any(|n| n == name) {
        return name.to_string();
    }
    names.into_iter().find(|n| n.eq_ignore_ascii_case(name)).unwrap_or_else(|| name.to_string())
}

fn source_refused(code: Code, path: &Path, why: &str) -> Error {
    Error::new(code, format!("{}: {why}", path.display())).hint("nothing was copied")
}

/// Latin letters with one accent, as base letter and combining mark, per mark. Enough for
/// `fold` to see `é` written as one character and as `e` plus U+0301 as the same name.
const ACCENTS: [(char, &str); 13] = [
    ('\u{300}', "àaèeìiòoùuǹnẁwỳy"),
    ('\u{301}', "áaéeíióoúuýyćcĺlńnŕrśsźzǵgḱkḿmṕpẃw"),
    ('\u{302}', "âaêeîiôoûuĉcĝgĥhĵjŝsŵwŷyẑz"),
    ('\u{303}', "ãañnõoĩiũuẽeỹy"),
    ('\u{304}', "āaēeīiōoūuȳyḡg"),
    ('\u{306}', "ăaĕeğgĭiŏoŭu"),
    ('\u{307}', "ėeċcġgżzḃbḋdḟfṁmṅnṗpṙrṡsṫtẇwẋxẏy"),
    ('\u{308}', "äaëeïiöoüuÿyḧhẅwẍxẗt"),
    ('\u{30a}', "åaůuẘwẙy"),
    ('\u{30b}', "őoűu"),
    ('\u{30c}', "ǎačcďděeǧgȟhǐiǰjǩkľlňnǒořršsťtǔužz"),
    ('\u{327}', "çcģgķkļlņnŗrşsţtȩeḑdḩh"),
    ('\u{328}', "ąaęeįiųuǫo"),
];

/// A name as a disk that ignores case and Unicode normalisation sees it: lower case, and a
/// Latin letter with one accent written as letter plus combining mark. Other precomposed
/// letters (Hangul, Greek with accents) are left as they are.
fn fold(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.to_lowercase().chars() {
        let decomposed = ACCENTS.iter().find_map(|(mark, pairs)| {
            let pairs: Vec<char> = pairs.chars().collect();
            pairs.chunks(2).find(|p| p[0] == c).map(|p| (p[1], *mark))
        });
        match decomposed {
            Some((base, mark)) => {
                out.push(base);
                out.push(mark);
            }
            None => out.push(c),
        }
    }
    out
}

/// Refuse a plan in which two sources would land on one file, or a file and a folder on one
/// name, on a disk that ignores case or normalisation: the second would overwrite the first.
fn refuse_clashes(plan: &[Planned]) -> Result<()> {
    let clash = |a: &str, b: &str| {
        Err(Error::new(Code::NameClash, format!("{a} and {b} would be the same file in the artifact"))
            .hint("nothing was copied; rename one of them or add them in two commands"))
    };
    let mut files: HashMap<String, String> = HashMap::new();
    let mut folders: HashMap<String, String> = HashMap::new();
    for p in plan {
        let shown = p.dest.join("/");
        if let Some(first) = files.insert(fold(&shown), shown.clone()) {
            return clash(&first, &shown);
        }
        for i in 1..p.dest.len() {
            let folder = p.dest[..i].join("/");
            folders.entry(fold(&folder)).or_insert(folder);
        }
    }
    for (folded, file) in &files {
        if let Some(folder) = folders.get(folded) {
            return clash(file, &format!("{folder}/"));
        }
    }
    Ok(())
}

/// A source path without trailing slashes or `.` parts. `link/` and `link/.` name what a link
/// points at; without them the link itself is looked at, and refused.
fn plain_source(src: &Path) -> PathBuf {
    let cleaned: PathBuf = src.components().collect();
    if cleaned.as_os_str().is_empty() {
        src.to_path_buf()
    } else {
        cleaned
    }
}

/// Look at every source of `add`: what will be copied, where to, and whether a limit would be
/// passed. Refuses a source that is or holds a symbolic link or a special file, and two sources
/// that would land on one file; skips dot files.
fn plan_add(sources: &[PathBuf], limits: &crate::config::Limits, warnings: &mut Vec<Warning>) -> Result<Vec<Planned>> {
    let mut plan: Vec<Planned> = Vec::new();
    let mut html_sources = Vec::new();
    for given in sources {
        let src = &plain_source(given);
        let st = std::fs::symlink_metadata(src).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::new(Code::NotFound, format!("no such source: {}", given.display()))
            } else {
                Error::io(given.display(), &e)
            }
        })?;
        let ft = st.file_type();
        if ft.is_symlink() {
            return Err(source_refused(Code::SourceSymlink, given, "the source is a symbolic link"));
        } else if ft.is_file() {
            let Some(name) = src.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
                return Err(source_refused(Code::NotRegular, given, "the file name is not UTF-8"));
            };
            if name.starts_with('.') {
                warnings.push(Warning::new("dot_file_skipped", format!("{name}: dot files are not copied")));
                continue;
            }
            if !paths::is_part_name(&name) {
                return Err(source_refused(Code::NotRegular, given, "the file name cannot be served"));
            }
            let lower = name.to_lowercase();
            if lower.ends_with(".html") || lower.ends_with(".htm") {
                html_sources.push(plan.len());
            }
            plan.push(Planned { top: src.clone(), below: Vec::new(), dest: vec![name], size: st.len() });
        } else if ft.is_dir() {
            let dir = Dir::open_path_nofollow(src).map_err(|e| {
                source_refused(Code::SourceSymlink, given, &format!("cannot open without following a link: {e}"))
            })?;
            walk_source(src, &dir, &mut Vec::new(), &mut plan)?;
        } else {
            return Err(source_refused(Code::NotRegular, given, "neither a regular file nor a folder"));
        }
    }
    // A single .html source becomes index.html, unless something else already is.
    if let [only] = html_sources.as_slice() {
        if !plan.iter().any(|p| p.dest.len() == 1 && fold(&p.dest[0]) == "index.html") {
            plan[*only].dest = vec!["index.html".into()];
        }
    }
    // `META.JSON` is `meta.json` on a disk that ignores case.
    let before = plan.len();
    plan.retain(|p| !(p.dest.len() == 1 && fold(&p.dest[0]) == meta::FILE));
    if plan.len() != before {
        warnings
            .push(Warning::new("meta_skipped", "a source named meta.json was not copied; the store writes that file"));
    }
    refuse_clashes(&plan)?;
    let total: u64 = plan.iter().map(|p| p.size).sum();
    let too_large =
        |what: String| Err(Error::new(Code::TooLarge, what).hint("nothing was copied; see [limits] in the config"));
    if let Some(big) = plan.iter().find(|p| p.size > limits.add_file_bytes) {
        return too_large(format!(
            "{} is {} bytes, over limits.add_file_bytes ({})",
            big.dest.join("/"),
            big.size,
            limits.add_file_bytes
        ));
    }
    if total > limits.add_total_bytes {
        return too_large(format!("{total} bytes in all, over limits.add_total_bytes ({})", limits.add_total_bytes));
    }
    if plan.len() as u64 > limits.add_files {
        return too_large(format!("{} files, over limits.add_files ({})", plan.len(), limits.add_files));
    }
    Ok(plan)
}

fn walk_source(top: &Path, dir: &Dir, below: &mut Vec<String>, plan: &mut Vec<Planned>) -> Result<()> {
    if below.len() > 64 {
        return Err(source_refused(Code::TooLarge, top, "folders nested more than 64 deep"));
    }
    let at = |below: &[String], name: &str| top.join(below.join("/")).join(name);
    for name in dir.names().map_err(|e| Error::io(top.display(), &e))? {
        if name.starts_with('.') {
            continue;
        }
        let st = dir.stat(&name).map_err(|e| Error::io(at(below, &name).display(), &e))?;
        match st.map(|s| (s.kind, s.size)) {
            Some((Kind::Symlink, _)) => {
                return Err(source_refused(Code::SourceSymlink, &at(below, &name), "the source holds a symbolic link"))
            }
            Some((Kind::File, size)) => {
                if !paths::is_part_name(&name) {
                    return Err(source_refused(Code::NotRegular, &at(below, &name), "the file name cannot be served"));
                }
                let mut parts = below.clone();
                parts.push(name);
                plan.push(Planned { top: top.to_path_buf(), below: parts.clone(), dest: parts, size });
            }
            Some((Kind::Dir, _)) => {
                if !paths::is_part_name(&name) {
                    return Err(source_refused(
                        Code::NotRegular,
                        &at(below, &name),
                        "the folder name cannot be served",
                    ));
                }
                let sub = dir
                    .open_dir(&name)
                    .map_err(|_| source_refused(Code::SourceSymlink, &at(below, &name), "changed while it was read"))?;
                below.push(name);
                walk_source(top, &sub, below, plan)?;
                below.pop();
            }
            Some((Kind::Other, _)) => {
                return Err(source_refused(Code::NotRegular, &at(below, &name), "neither a regular file nor a folder"))
            }
            None => {}
        }
    }
    Ok(())
}

/// Before the first byte: every folder on the way to a planned file must be a folder or not
/// there yet, and the file's own name must not be a folder. A link in the way is exit 5, as
/// everywhere below the root.
fn check_destinations(artifact: &Dir, plan: &[Planned]) -> Result<()> {
    for item in plan {
        let shown = item.dest.join("/");
        let mut owned: Option<Dir> = None;
        for (i, part) in item.dest.iter().enumerate() {
            let last = i + 1 == item.dest.len();
            let here = owned.as_ref().unwrap_or(artifact);
            let st = here.stat(part).map_err(|e| Error::io(&shown, &e))?;
            let what = item.dest[..=i].join("/");
            match st.map(|s| s.kind) {
                None => break,
                Some(Kind::Symlink) if !last => {
                    return Err(refusal_error(Refusal::Symlink, &what).hint("nothing was copied"));
                }
                Some(Kind::Dir) if !last => owned = Some(here.open_dir(part).map_err(|r| refusal_error(r, &what))?),
                Some(Kind::Dir) => {
                    return Err(Error::new(
                        Code::Conflict,
                        format!("{what} is a folder in the artifact; add will not replace it"),
                    )
                    .hint("nothing was copied"));
                }
                Some(_) if !last => {
                    return Err(Error::new(Code::Conflict, format!("{what} is a file in the artifact, not a folder"))
                        .hint("nothing was copied"));
                }
                // A file (or a link, which the rename replaces without following) of that name.
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// One file written under its temporary name, waiting to be renamed into place.
struct Staged {
    folders: Vec<String>,
    tmp: String,
    name: String,
    bytes: u64,
}

/// The folder `folders` below the artifact, made when `create` is set. `None` is the artifact
/// folder itself.
fn dest_dir(artifact: &Dir, folders: &[String], create: bool) -> Result<Option<Dir>> {
    let mut owned: Option<Dir> = None;
    for part in folders {
        let here = owned.as_ref().unwrap_or(artifact);
        if create {
            here.mkdir(part).map_err(|e| Error::io(format!("cannot create {part}"), &e))?;
        }
        owned = Some(here.open_dir(part).map_err(|r| refusal_error(r, part))?);
    }
    Ok(owned)
}

/// The one place `add` removes a file: a temporary file it wrote itself, or one a killed run
/// left (`sweep_stale_temps`). Never a folder.
fn unlink_temp(dir: &Dir, name: &str) {
    if temp_owner(name).is_some() {
        let _ = dir.unlink_file(name);
    }
}

/// Remove the temporary files of `staged` again.
fn discard(artifact: &Dir, staged: &[Staged]) {
    for s in staged {
        if let Ok(d) = dest_dir(artifact, &s.folders, false) {
            unlink_temp(d.as_ref().unwrap_or(artifact), &s.tmp);
        }
    }
}

/// Phase one of `add`: write every planned file under a temporary name beside its place. On
/// any failure every temporary file is removed and nothing has changed for a reader.
fn stage(artifact: &Dir, plan: &[Planned], cfg: &Config) -> Result<Vec<Staged>> {
    let mut staged = Vec::with_capacity(plan.len());
    for item in plan {
        match stage_one(artifact, item, cfg.limits.add_file_bytes) {
            Ok(s) => staged.push(s),
            Err(e) => {
                discard(artifact, &staged);
                return Err(e);
            }
        }
        test_pause(cfg);
    }
    Ok(staged)
}

/// Phase two: one rename per file. Returns the names as written and the bytes. `pause` is the
/// test hook, so a test can run two of these at once.
fn put_in_place(artifact: &Dir, staged: &[Staged], pause: impl Fn()) -> Result<(Vec<String>, u64)> {
    let mut copied = Vec::with_capacity(staged.len());
    let mut bytes = 0;
    for (i, s) in staged.iter().enumerate() {
        let mut shown = s.folders.clone();
        shown.push(s.name.clone());
        let shown = shown.join("/");
        let done = dest_dir(artifact, &s.folders, false).and_then(|d| {
            let dir = d.as_ref().unwrap_or(artifact);
            dir.rename(&s.tmp, dir, &s.name).map_err(|e| Error::io(format!("cannot put {shown} in place"), &e))
        });
        if let Err(e) = done {
            discard(artifact, &staged[i..]);
            return Err(e.hint(format!("{} of {} files were put in place before this one", i, staged.len())));
        }
        copied.push(shown);
        bytes += s.bytes;
        pause();
    }
    Ok((copied, bytes))
}

/// A pause after each staged file and after each rename, so a test can kill `add` in the middle
/// of a copy or run two at once. Only in debug builds; a release binary has no such hook.
#[cfg(debug_assertions)]
fn test_pause(cfg: &Config) {
    if let Some(ms) = cfg.env.get("ARTIFACTS_TEST_ADD_PAUSE_MS").and_then(|v| v.parse::<u64>().ok()) {
        std::thread::sleep(Duration::from_millis(ms.min(10_000)));
    }
}

#[cfg(not(debug_assertions))]
fn test_pause(_: &Config) {}

/// Write one planned file into its folder under a temporary name, created with `O_EXCL`. The
/// source is opened again without following a link, and read only up to the limit: a file that
/// grew since it was planned is refused.
fn stage_one(artifact: &Dir, item: &Planned, limit: u64) -> Result<Staged> {
    let shown = item.top.join(item.below.join("/"));
    let changed = |why: &str| source_refused(Code::SourceSymlink, &shown, why);
    let source = if item.below.is_empty() {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&item.top)
            .map_err(|_| changed("became a link or vanished while it was copied"))?;
        if paths::fstat(&f).map(|s| s.kind).ok() != Some(Kind::File) {
            return Err(source_refused(Code::NotRegular, &shown, "no longer a regular file"));
        }
        f
    } else {
        let top =
            Dir::open_path_nofollow(&item.top).map_err(|_| changed("became a link or vanished while it was copied"))?;
        let parts: Vec<&str> = item.below.iter().map(String::as_str).collect();
        match paths::open_beneath(&top, &parts, Want::File) {
            Ok(Opened::File(f)) => f,
            _ => return Err(changed("became a link or vanished while it was copied")),
        }
    };
    let (name, folders) = item.dest.split_last().ok_or_else(|| Error::new(Code::Io, "empty destination"))?;
    let owned = dest_dir(artifact, folders, true)?;
    let dir = owned.as_ref().unwrap_or(artifact);
    let rand = util::hex(&util::random_bytes::<6>().map_err(|e| Error::io("no random bytes", &e))?);
    let tmp = format!(".{}.{rand}.tmp", std::process::id());
    let mut out =
        dir.create_new(&tmp).map_err(|e| Error::io(format!("cannot write into {}", item.dest.join("/")), &e))?;
    let result = match std::io::copy(&mut source.take(limit + 1), &mut out) {
        Ok(n) if n > limit => Err(Error::new(
            Code::TooLarge,
            format!("{} grew past limits.add_file_bytes while it was copied", shown.display()),
        )
        .hint("nothing was put in place")),
        Ok(n) => Ok(n),
        Err(e) => Err(Error::io(format!("cannot copy {}", shown.display()), &e)),
    };
    match result {
        Ok(bytes) => Ok(Staged { folders: folders.to_vec(), tmp, name: name.clone(), bytes }),
        Err(e) => {
            unlink_temp(dir, &tmp);
            Err(e)
        }
    }
}

/// The process id in the name of a temporary file this crate writes (`.<pid>.<rand>.tmp` by
/// `add`, `.<name>.<pid>.<rand>.tmp` by an atomic write), or `None` for any other name.
pub fn temp_owner(name: &str) -> Option<i32> {
    let inner = name.strip_prefix('.')?.strip_suffix(".tmp")?;
    let (rest, rand) = inner.rsplit_once('.')?;
    if rand.len() != 12 || !rand.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pid = rest.rsplit_once('.').map_or(rest, |(_, p)| p);
    if pid.is_empty() || pid.len() > 10 || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid.parse().ok().filter(|p| *p > 0)
}

/// Whether no process has this id any more.
fn process_gone(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists; nothing is sent.
    let r = unsafe { libc::kill(pid, 0) };
    r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Every temporary file below `dir` whose process is gone, as `(folder, name, path)`, where
/// `path` is relative to `dir`. Dot folders are not entered.
fn stale_temps_in(dir: &Dir, at: &str, depth: u32, f: &mut dyn FnMut(&Dir, &str, String)) {
    if depth > 64 {
        return;
    }
    for name in dir.names().unwrap_or_default() {
        let here = if at.is_empty() { name.clone() } else { format!("{at}/{name}") };
        match dir.stat(&name) {
            Ok(Some(s)) if s.kind == Kind::File => {
                if temp_owner(&name).is_some_and(|pid| pid != std::process::id() as i32 && process_gone(pid)) {
                    f(dir, &name, here);
                }
            }
            Ok(Some(s)) if s.kind == Kind::Dir && !name.starts_with('.') => {
                if let Ok(sub) = dir.open_dir(&name) {
                    stale_temps_in(&sub, &here, depth + 1, f);
                }
            }
            _ => {}
        }
    }
}

/// Temporary files a killed `add` or write left in an artifact folder, relative to it. For
/// `doctor`.
pub fn stale_temps(dir: &Dir) -> Vec<String> {
    let mut out = Vec::new();
    stale_temps_in(dir, "", 0, &mut |_, _, path| out.push(path));
    out
}

/// Remove what `stale_temps` finds. `add` does this under the artifact's lock.
fn sweep_stale_temps(dir: &Dir) {
    stale_temps_in(dir, "", 0, &mut |folder, name, _| unlink_temp(folder, name));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(id: Option<&str>, herd: Option<&str>) -> Caller {
        Caller {
            harness: id.map(|_| "claude".to_string()),
            id: id.map(str::to_string),
            herd: herd.map(str::to_string),
            pane: None,
            cwd: Some("/home/user/app".into()),
        }
    }

    #[test]
    fn t5_m6_a_session_is_noted_once_and_matched_by_id_then_herd() {
        let mut m = Object::new();
        note_session(&mut m, &who(None, None), "created", "t0");
        assert!(!m.contains_key("sessions"), "no id and no herd id: nothing is recorded");

        note_session(&mut m, &who(None, Some("s_1")), "created", "t1");
        note_session(&mut m, &who(None, Some("s_1")), "updated", "t2");
        assert_eq!(
            m["sessions"],
            json!([{"herd": "s_1", "cwd": "/home/user/app", "first_seen": "t1",
                                         "evidence": ["created", "updated"]}])
        );

        // The same herd session, now with a harness id: the entry gains it and keeps `herd`.
        note_session(&mut m, &who(Some("abc"), Some("s_1")), "updated", "t3");
        let s = m["sessions"].as_array().unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(
            (s[0]["id"].as_str(), s[0]["herd"].as_str(), s[0]["harness"].as_str()),
            (Some("abc"), Some("s_1"), Some("claude"))
        );

        // Another session is appended.
        note_session(&mut m, &who(Some("def"), None), "updated", "t4");
        assert_eq!(m["sessions"].as_array().unwrap().len(), 2);
        assert_eq!(m["sessions"][1]["evidence"], json!(["updated"]));
    }

    #[test]
    fn versions_count_on_and_keep_the_last_ones_with_their_authors() {
        let mut m = Object::new();
        assert_eq!(version_of(&m), 0, "an artifact from before versions is at 0");
        assert_eq!(note_version(&mut m, &who(Some("abc12345-x"), Some("s_1")), "new", "t1"), 1);
        assert_eq!(
            m["versions"],
            json!([{"n": 1, "at": "t1", "op": "new", "harness": "claude", "session": "abc12345-x", "herd": "s_1"}])
        );
        assert_eq!(note_version(&mut m, &who(None, None), "touch", "t2"), 2);
        assert_eq!(m["versions"][1], json!({"n": 2, "at": "t2", "op": "touch"}), "no author known: none recorded");
        assert_eq!(by_words(latest_version(&m).unwrap()), "");
        for i in 3..=60 {
            note_version(&mut m, &who(Some("def"), None), "touch", &format!("t{i}"));
        }
        let list = m["versions"].as_array().unwrap();
        assert_eq!((m["version"].as_u64(), list.len()), (Some(60), VERSIONS_KEPT));
        assert_eq!((list[0]["n"].as_u64(), list[VERSIONS_KEPT - 1]["n"].as_u64()), (Some(11), Some(60)));
        assert_eq!(by_words(latest_version(&m).unwrap()), "claude def");
        // `--if-match`: the version it names, or exit 7 saying who moved it on.
        let key = Key::new("plans", "x").unwrap();
        assert!(check_if_match(&m, None, &key, "nothing").is_ok());
        assert!(check_if_match(&m, Some(60), &key, "nothing").is_ok());
        let err = check_if_match(&m, Some(59), &key, "nothing was recorded").unwrap_err();
        assert_eq!((err.code, err.code.exit(), err.code.as_str()), (Code::Stale, 7, "stale"));
        assert_eq!(
            err.message,
            "plans/x is at version 60 (by claude def at t60), not 59: it changed after you read it"
        );
        assert!(err.hint.unwrap().starts_with("nothing was recorded; "));
        assert!(check_if_match(&Object::new(), Some(0), &key, "nothing").is_ok(), "0 matches a v1 file");
    }

    fn planned(dest: &[&str]) -> Planned {
        Planned { top: PathBuf::new(), below: Vec::new(), dest: dest.iter().map(|s| s.to_string()).collect(), size: 1 }
    }

    #[test]
    fn fold_and_clashes() {
        for (_, pairs) in ACCENTS {
            assert_eq!(pairs.chars().count() % 2, 0, "{pairs}");
        }
        assert_eq!(fold("Caf\u{e9}.TXT"), fold("cafe\u{301}.txt"));
        assert_eq!(fold("\u{c9}t\u{e9}"), fold("e\u{301}te\u{301}"));
        assert_ne!(fold("caf\u{e9}"), fold("caf\u{e8}"));
        assert_ne!(fold("a.png"), fold("b.png"));
        assert!(refuse_clashes(&[planned(&["x.png"]), planned(&["y.png"]), planned(&["d", "x.png"])]).is_ok());
        for clash in [
            vec![planned(&["x.png"]), planned(&["x.png"])],
            vec![planned(&["Data.JSON"]), planned(&["data.json"])],
            vec![planned(&["d", "A.txt"]), planned(&["D", "a.txt"])],
            vec![planned(&["sub"]), planned(&["sub", "inner.txt"])],
            vec![planned(&["Sub", "x", "y"]), planned(&["sub", "X"])],
        ] {
            let err = refuse_clashes(&clash).unwrap_err();
            assert_eq!((err.code, err.code.exit()), (Code::NameClash, 3));
        }
    }

    #[test]
    fn temporary_names() {
        assert_eq!(temp_owner(".123.0123456789ab.tmp"), Some(123));
        assert_eq!(temp_owner(".meta.json.77.abcdefabcdef.tmp"), Some(77));
        for other in [
            ".123.0123456789ab",
            "123.0123456789ab.tmp",
            ".x.0123456789ab.tmp",
            ".123.01234.tmp",
            ".0.0123456789ab.tmp",
            "index.html",
        ] {
            assert_eq!(temp_owner(other), None, "{other}");
        }
        assert!(!process_gone(std::process::id() as i32));
    }

    #[test]
    fn a_source_that_grew_past_the_limit_since_it_was_planned_is_refused_and_leaves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("grows.bin");
        let artifact = tmp.path().join("artifact");
        std::fs::create_dir_all(&artifact).unwrap();
        // Planned at 10 bytes; 200 by the time it is copied; the limit is 100.
        std::fs::write(&src, vec![b'x'; 200]).unwrap();
        let item = Planned { top: src, below: Vec::new(), dest: vec!["grows.bin".into()], size: 10 };
        let dir = Dir::open_path(&artifact).unwrap();
        let err = stage_one(&dir, &item, 100).err().expect("refused");
        assert_eq!(err.code, Code::TooLarge);
        assert!(err.message.contains("grew past"), "{}", err.message);
        assert_eq!(dir.names().unwrap(), Vec::<String>::new(), "no temporary file is left");
        // At the limit it is staged under a temporary name, not yet in place.
        let ok = Planned { size: 100, ..item };
        std::fs::write(&ok.top, vec![b'x'; 100]).unwrap();
        let staged = stage_one(&dir, &ok, 100).unwrap();
        assert_eq!(staged.bytes, 100);
        assert_eq!(dir.names().unwrap(), vec![staged.tmp.clone()]);
        put_in_place(&dir, &[staged], || {}).unwrap();
        assert_eq!(dir.names().unwrap(), vec!["grows.bin"]);
    }

    #[test]
    fn key_rules() {
        assert_eq!(Key::parse("reviews/widget").unwrap().flat(), "reviews__widget");
        assert_eq!(Key::parse("Old_Cat/v1.2").unwrap().path(), "Old_Cat/v1.2");
        for bad in ["reviews", "a/b/c", "../x", "a/..", ".git/config", "a/.b", "/a/b", ""] {
            assert!(Key::parse(bad).is_none(), "{bad}");
        }
    }
}
