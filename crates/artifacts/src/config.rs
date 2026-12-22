//! Config: load, merge, validate, show.
//!
//! Precedence per value: command-line flag, `ARTIFACTS_*` variable, the file, the built-in
//! default. There is no key for the bind address.

use crate::error::{Error, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const EXAMPLE: &str = include_str!("../config.example.toml");

/// The environment a command sees. Tests build one by hand instead of changing the process's.
#[derive(Debug, Clone, Default)]
pub struct Env(pub BTreeMap<String, String>);

impl Env {
    pub fn process() -> Env {
        Env(std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect())
    }

    /// A variable that is set and not empty.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str).filter(|v| !v.is_empty())
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) -> &mut Self {
        self.0.insert(key.to_string(), value.into());
        self
    }
}

/// What a caller may override when loading.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// `None`: the process environment.
    pub env: Option<Env>,
    /// `--port`.
    pub port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryMode {
    Auto,
    Off,
}

#[derive(Debug, Clone)]
pub struct Harness {
    pub name: String,
    pub session_env: Vec<String>,
    pub resume: String,
}

#[derive(Debug, Clone)]
pub struct Limits {
    pub meta_bytes: u64,
    pub html_bytes: u64,
    pub add_file_bytes: u64,
    pub add_total_bytes: u64,
    pub add_files: u64,
    pub header_bytes: u64,
    pub check_max_height: u32,
}

#[derive(Debug, Clone)]
pub struct Pages {
    pub skeleton: bool,
    pub scripts: Vec<String>,
    pub styles: Vec<String>,
    pub fonts: Vec<String>,
    pub images: Vec<String>,
    pub connect: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// The config file that was read, if any.
    pub file: Option<PathBuf>,
    pub home: PathBuf,
    pub root: PathBuf,
    pub state: PathBuf,
    pub categories: Vec<String>,
    pub other_categories: bool,
    pub history_mode: HistoryMode,
    pub quiet_seconds: u64,
    pub every_seconds: u64,
    pub port: u16,
    pub url_host: String,
    pub index: bool,
    pub reload: bool,
    pub max_connections: usize,
    pub frame_ancestors: Vec<String>,
    pub pages: Pages,
    pub limits: Limits,
    pub session_command: Vec<String>,
    pub key_harness: String,
    pub key_id: String,
    pub key_herd: String,
    /// Built-in harnesses first, in the order claude, codex, pi; then those the file adds.
    pub harnesses: Vec<Harness>,
    pub chrome: String,
    pub views: Vec<(String, u32)>,
    /// Where each value came from: `default`, `file`, `env NAME` or `flag`.
    pub sources: BTreeMap<String, String>,
    /// The environment the config was loaded with; the caller lookup reads it too.
    pub env: Env,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawFile {
    store: Option<RawStore>,
    history: Option<RawHistory>,
    serve: Option<RawServe>,
    pages: Option<RawPages>,
    limits: Option<RawLimits>,
    session: Option<RawSession>,
    harness: Option<BTreeMap<String, RawHarness>>,
    check: Option<RawCheck>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawStore {
    root: Option<String>,
    state: Option<String>,
    categories: Option<Vec<String>>,
    other_categories: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawHistory {
    mode: Option<String>,
    quiet_seconds: Option<u64>,
    every_seconds: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawServe {
    port: Option<u16>,
    url_host: Option<String>,
    index: Option<bool>,
    reload: Option<bool>,
    max_connections: Option<usize>,
    frame_ancestors: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPages {
    isolation: Option<String>,
    skeleton: Option<bool>,
    scripts: Option<Vec<String>>,
    styles: Option<Vec<String>>,
    fonts: Option<Vec<String>>,
    images: Option<Vec<String>>,
    connect: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    meta_bytes: Option<u64>,
    html_bytes: Option<u64>,
    add_file_bytes: Option<u64>,
    add_total_bytes: Option<u64>,
    add_files: Option<u64>,
    header_bytes: Option<u64>,
    check_max_height: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSession {
    command: Option<Vec<String>>,
    keys: Option<RawKeys>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawKeys {
    harness: Option<String>,
    id: Option<String>,
    herd: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawHarness {
    session_env: Option<Vec<String>>,
    resume: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawCheck {
    chrome: Option<String>,
    views: Option<BTreeMap<String, u32>>,
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// `~` and `~/…` become the home folder.
pub fn expand(text: &str, home: &Path) -> PathBuf {
    if text == "~" {
        home.to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(text)
    }
}

/// A plain `https://host` or `http://host:port` origin: no path, no wildcard, nothing that
/// could end a header value early.
pub fn is_origin(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")) else {
        return false;
    };
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let host_ok = !host.is_empty()
        && !host.starts_with(['.', '-'])
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()));
    host_ok && port_ok
}

fn safe_path(key: &str, path: &Path, home: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(Error::config(format!("{key} must be an absolute path, got {}", path.display())));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Error::config(format!("{key} must not contain '..'")));
    }
    if path == Path::new("/") || path == home {
        return Err(Error::config(format!("{key} must not be / or the home folder")));
    }
    Ok(())
}

impl Config {
    /// Where the config file is looked for, and whether that place was named explicitly.
    pub fn file_path(env: &Env) -> Result<(Option<PathBuf>, bool)> {
        if let Some(v) = env.0.get("ARTIFACTS_CONFIG") {
            return Ok(if v.is_empty() { (None, true) } else { (Some(PathBuf::from(v)), true) });
        }
        if let Some(x) = env.get("XDG_CONFIG_HOME") {
            return Ok((Some(Path::new(x).join("artifacts/config.toml")), false));
        }
        let home = env.get("HOME").ok_or_else(|| Error::config("HOME is not set"))?;
        Ok((Some(Path::new(home).join(".config/artifacts/config.toml")), false))
    }

    pub fn load(opts: &LoadOptions) -> Result<Config> {
        let env = opts.env.clone().unwrap_or_else(Env::process);
        let home = PathBuf::from(env.get("HOME").ok_or_else(|| Error::config("HOME is not set"))?);
        let (path, explicit) = Self::file_path(&env)?;
        let mut file = None;
        let mut raw = RawFile::default();
        if let Some(p) = path {
            match std::fs::read_to_string(&p) {
                Ok(text) => {
                    raw = toml::from_str(&text)
                        .map_err(|e| Error::config(format!("{}: {}", p.display(), e.to_string().trim_end())))?;
                    file = Some(p);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => {}
                Err(e) => return Err(Error::config(format!("config file {}: {e}", p.display()))),
            }
        }

        let mut sources = BTreeMap::new();
        let mut src = |key: &str, from_file: bool| {
            sources.insert(key.to_string(), if from_file { "file" } else { "default" }.to_string());
        };
        // One value: the file's when it has one, else the default; the source is recorded.
        macro_rules! pick {
            ($key:expr, $file:expr, $default:expr) => {{
                let v = $file;
                src($key, v.is_some());
                v.unwrap_or_else(|| $default)
            }};
        }

        let store = raw.store.unwrap_or_default();
        let history = raw.history.unwrap_or_default();
        let serve = raw.serve.unwrap_or_default();
        let pages = raw.pages.unwrap_or_default();
        let limits = raw.limits.unwrap_or_default();
        let session = raw.session.unwrap_or_default();
        let keys = session.keys.unwrap_or_default();
        let check = raw.check.unwrap_or_default();

        let default_root = match env.get("XDG_DATA_HOME") {
            Some(x) => Path::new(x).join("artifacts"),
            None => home.join(".local/share/artifacts"),
        };
        let default_state = match env.get("XDG_STATE_HOME") {
            Some(x) => Path::new(x).join("artifacts"),
            None => home.join(".local/state/artifacts"),
        };
        let mut root = pick!("store.root", store.root.map(|s| expand(&s, &home)), default_root);
        let mut state = pick!("store.state", store.state.map(|s| expand(&s, &home)), default_state);
        let categories = pick!(
            "store.categories",
            store.categories,
            strings(&["plans", "incidents", "reviews", "designs", "boards", "misc"])
        );
        let other_categories = pick!("store.other_categories", store.other_categories, false);
        let mode = pick!("history.mode", history.mode, "auto".to_string());
        let quiet_seconds = pick!("history.quiet_seconds", history.quiet_seconds, 20);
        let every_seconds = pick!("history.every_seconds", history.every_seconds, 15);
        let mut port = pick!("serve.port", serve.port, 4848);
        let url_host = pick!("serve.url_host", serve.url_host, "localhost".to_string());
        let index = pick!("serve.index", serve.index, true);
        let reload = pick!("serve.reload", serve.reload, true);
        let max_connections = pick!("serve.max_connections", serve.max_connections, 64);
        let frame_ancestors = pick!("serve.frame_ancestors", serve.frame_ancestors, Vec::new());
        let isolation = pick!("pages.isolation", pages.isolation, "sandbox".to_string());
        let pages = Pages {
            skeleton: pick!("pages.skeleton", pages.skeleton, true),
            scripts: pick!(
                "pages.scripts",
                pages.scripts,
                strings(&[
                    "https://cdnjs.cloudflare.com",
                    "https://cdn.jsdelivr.net",
                    "https://unpkg.com",
                    "https://cdn.tailwindcss.com",
                    "https://code.jquery.com",
                ])
            ),
            styles: pick!("pages.styles", pages.styles, strings(&["https://fonts.googleapis.com"])),
            fonts: pick!("pages.fonts", pages.fonts, strings(&["https://fonts.gstatic.com"])),
            images: pick!("pages.images", pages.images, Vec::new()),
            connect: pick!("pages.connect", pages.connect, Vec::new()),
        };
        let limits = Limits {
            meta_bytes: pick!("limits.meta_bytes", limits.meta_bytes, 262_144),
            html_bytes: pick!("limits.html_bytes", limits.html_bytes, 16_777_216),
            add_file_bytes: pick!("limits.add_file_bytes", limits.add_file_bytes, 67_108_864),
            add_total_bytes: pick!("limits.add_total_bytes", limits.add_total_bytes, 536_870_912),
            add_files: pick!("limits.add_files", limits.add_files, 2000),
            header_bytes: pick!("limits.header_bytes", limits.header_bytes, 16_384),
            check_max_height: pick!("limits.check_max_height", limits.check_max_height, 40_000),
        };
        let session_command = pick!("session.command", session.command, Vec::new());
        let key_harness = pick!("session.keys.harness", keys.harness, "harness".to_string());
        let key_id = pick!("session.keys.id", keys.id, "id".to_string());
        let key_herd = pick!("session.keys.herd", keys.herd, "herd".to_string());
        let mut chrome = pick!("check.chrome", check.chrome, String::new());
        let views = pick!(
            "check.views",
            check.views.map(|m| {
                let mut v: Vec<(String, u32)> = m.into_iter().collect();
                // Widest first, so "desktop" comes before "phone" as in v1's output.
                v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                v
            }),
            vec![("desktop".to_string(), 1440), ("phone".to_string(), 390)]
        );

        // Harness tables: product facts built in, overridden key by key, extended by new names.
        let mut harnesses = vec![
            Harness {
                name: "claude".into(),
                session_env: strings(&["CLAUDE_CODE_SESSION_ID"]),
                resume: "cd {cwd} && claude --resume {id}".into(),
            },
            Harness {
                name: "codex".into(),
                session_env: strings(&["CODEX_THREAD_ID"]),
                resume: "cd {cwd} && codex resume {id}".into(),
            },
            Harness { name: "pi".into(), session_env: Vec::new(), resume: String::new() },
        ];
        for h in &harnesses {
            src(&format!("harness.{}", h.name), false);
        }
        for (name, table) in raw.harness.unwrap_or_default() {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return Err(Error::config(format!("harness name {name:?}: letters, digits, '-' and '_' only")));
            }
            src(&format!("harness.{name}"), true);
            let at = match harnesses.iter().position(|h| h.name == name) {
                Some(i) => i,
                None => {
                    harnesses.push(Harness { name: name.clone(), session_env: Vec::new(), resume: String::new() });
                    harnesses.len() - 1
                }
            };
            if let Some(v) = table.session_env {
                harnesses[at].session_env = v;
            }
            if let Some(v) = table.resume {
                harnesses[at].resume = v;
            }
        }

        // Variables, then flags.
        if let Some(v) = env.get("ARTIFACTS_ROOT") {
            root = expand(v, &home);
            sources.insert("store.root".into(), "env ARTIFACTS_ROOT".into());
        }
        if let Some(v) = env.get("ARTIFACTS_STATE") {
            state = expand(v, &home);
            sources.insert("store.state".into(), "env ARTIFACTS_STATE".into());
        }
        if let Some(v) = env.get("ARTIFACTS_PORT") {
            port = v.parse().map_err(|_| Error::config(format!("ARTIFACTS_PORT must be a port number, got {v:?}")))?;
            sources.insert("serve.port".into(), "env ARTIFACTS_PORT".into());
        }
        if let Some(v) = env.get("ARTIFACTS_CHROME") {
            chrome = v.to_string();
            sources.insert("check.chrome".into(), "env ARTIFACTS_CHROME".into());
        }
        if let Some(p) = opts.port {
            port = p;
            sources.insert("serve.port".into(), "flag".into());
        }

        // Rules.
        safe_path("store.root", &root, &home)?;
        safe_path("store.state", &state, &home)?;
        if root.starts_with(&state) || state.starts_with(&root) {
            return Err(Error::config("store.root and store.state must not be inside each other"));
        }
        for c in &categories {
            if !crate::paths::is_create_name(c) {
                return Err(Error::config(format!("store.categories: {c:?} must match [a-z0-9][a-z0-9-]{{0,59}}")));
            }
        }
        let history_mode = match mode.as_str() {
            "auto" => HistoryMode::Auto,
            "off" => HistoryMode::Off,
            other => return Err(Error::config(format!("history.mode must be \"auto\" or \"off\", got {other:?}"))),
        };
        if url_host != "localhost" && url_host != "127.0.0.1" {
            return Err(Error::config("serve.url_host must be \"localhost\" or \"127.0.0.1\""));
        }
        match isolation.as_str() {
            "sandbox" => {}
            "host" => return Err(Error::config("pages.isolation = \"host\" is not built yet; use \"sandbox\"")),
            other => return Err(Error::config(format!("pages.isolation must be \"sandbox\", got {other:?}"))),
        }
        for (key, list) in [
            ("serve.frame_ancestors", &frame_ancestors),
            ("pages.scripts", &pages.scripts),
            ("pages.styles", &pages.styles),
            ("pages.fonts", &pages.fonts),
            ("pages.images", &pages.images),
            ("pages.connect", &pages.connect),
        ] {
            if let Some(bad) = list.iter().find(|o| !is_origin(o)) {
                return Err(Error::config(format!(
                    "{key}: {bad:?} is not a plain origin (https://host or http://host:port)"
                )));
            }
        }
        if max_connections == 0 {
            return Err(Error::config("serve.max_connections must be at least 1"));
        }
        if limits.header_bytes < 256 {
            return Err(Error::config("limits.header_bytes must be at least 256"));
        }
        if every_seconds == 0 {
            return Err(Error::config("history.every_seconds must be at least 1"));
        }
        for (name, width) in &views {
            let name_ok = !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
            if !name_ok || !(100..=10_000).contains(width) {
                return Err(Error::config(format!(
                    "check.views: {name:?} = {width} (lower-case name, width 100 to 10000)"
                )));
            }
        }

        // Test interlock.
        if let Some(sandbox) = env.get("ARTIFACTS_SANDBOX") {
            let sandbox = Path::new(sandbox);
            let mut inside = vec![("store.root", &root), ("store.state", &state), ("HOME", &home)];
            if let Some(f) = &file {
                inside.push(("the config file", f));
            }
            for (what, p) in inside {
                if !sandbox.is_absolute() || !p.starts_with(sandbox) {
                    return Err(Error::config(format!(
                        "ARTIFACTS_SANDBOX is set and {what} ({}) is outside {}",
                        p.display(),
                        sandbox.display()
                    )));
                }
            }
        }

        Ok(Config {
            file,
            home,
            root,
            state,
            categories,
            other_categories,
            history_mode,
            quiet_seconds,
            every_seconds,
            port,
            url_host,
            index,
            reload,
            max_connections,
            frame_ancestors,
            pages,
            limits,
            session_command,
            key_harness,
            key_id,
            key_herd,
            harnesses,
            chrome,
            views,
            sources,
            env,
        })
    }

    /// `http://<url_host>:<port>`, the base of every printed address.
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.url_host, self.port)
    }

    /// The effective config as one JSON document, with the source of every value.
    pub fn show(&self) -> Value {
        let harness: serde_json::Map<String, Value> = self
            .harnesses
            .iter()
            .map(|h| (h.name.clone(), json!({"session_env": h.session_env, "resume": h.resume})))
            .collect();
        let views: serde_json::Map<String, Value> = self.views.iter().map(|(n, w)| (n.clone(), json!(w))).collect();
        json!({
            "file": self.file,
            "values": {
                "store": {"root": self.root, "state": self.state, "categories": self.categories,
                          "other_categories": self.other_categories},
                "history": {"mode": if self.history_mode == HistoryMode::Auto { "auto" } else { "off" },
                            "quiet_seconds": self.quiet_seconds, "every_seconds": self.every_seconds},
                "serve": {"port": self.port, "url_host": self.url_host, "index": self.index,
                          "reload": self.reload, "max_connections": self.max_connections,
                          "frame_ancestors": self.frame_ancestors},
                "pages": {"isolation": "sandbox", "skeleton": self.pages.skeleton,
                          "scripts": self.pages.scripts, "styles": self.pages.styles,
                          "fonts": self.pages.fonts, "images": self.pages.images,
                          "connect": self.pages.connect},
                "limits": {"meta_bytes": self.limits.meta_bytes, "html_bytes": self.limits.html_bytes,
                           "add_file_bytes": self.limits.add_file_bytes,
                           "add_total_bytes": self.limits.add_total_bytes,
                           "add_files": self.limits.add_files, "header_bytes": self.limits.header_bytes,
                           "check_max_height": self.limits.check_max_height},
                "session": {"command": self.session_command,
                            "keys": {"harness": self.key_harness, "id": self.key_id, "herd": self.key_herd}},
                "harness": harness,
                "check": {"chrome": self.chrome, "views": views},
            },
            "sources": self.sources,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_plain() {
        for ok in ["https://fonts.example", "http://127.0.0.1:4849", "https://a-b.example:8443"] {
            assert!(is_origin(ok), "{ok}");
        }
        for bad in [
            "https://*.example",
            "https://a.example/path",
            "https://a.example; script-src *",
            "https://a.example'",
            "ftp://a.example",
            "a.example",
            "https://",
            "https://a.example:",
            "https://a.example:80a",
            "https://a.example\r\nX: y",
            "https://a b",
        ] {
            assert!(!is_origin(bad), "{bad}");
        }
    }

    #[test]
    fn tilde_expands_to_home() {
        let home = Path::new("/home/user");
        assert_eq!(expand("~", home), home);
        assert_eq!(expand("~/x/y", home), Path::new("/home/user/x/y"));
        assert_eq!(expand("/abs", home), Path::new("/abs"));
        assert_eq!(expand("~other/x", home), Path::new("~other/x"));
    }
}
