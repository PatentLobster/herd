//! A profile directory built from `profiles/example/` and edited per test.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use herd_protocol::Home;

use crate::home::example_profile_dir;

/// The TOML files and templates of one profile. Comments of the example are not kept: files
/// are written back from their parsed tables.
#[derive(Clone, Debug, Default)]
pub struct ProfileBuilder {
    /// `profile.toml`, `policy.toml`, `rules.toml`, `harness/<id>.toml`, … by path relative
    /// to `profile/`.
    tables: BTreeMap<String, toml::Table>,
    /// Files under `profile/templates/`, by path relative to it.
    templates: BTreeMap<String, String>,
    /// Files outside the home that the profile names (the artifacts config of `for_tests`),
    /// written by `write`.
    extra: Vec<(PathBuf, String)>,
    /// Directories outside the home that the profile names, created by `write`.
    dirs: Vec<PathBuf>,
}

/// Splits `a.b."c.d"` into `["a", "b", "c.d"]`.
fn split_key(dotted: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in dotted.chars() {
        match c {
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

fn read_dir_files(dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if entry.file_type()?.is_dir() {
            read_dir_files(&entry.path(), &rel, out)?;
        } else {
            out.insert(rel, std::fs::read_to_string(entry.path())?);
        }
    }
    Ok(())
}

impl ProfileBuilder {
    /// The example profile, parsed from `profiles/example/` (every `.toml` file at its top
    /// level and under `harness/`, every file under `templates/`).
    pub fn example() -> Self {
        Self::from_dir(&example_profile_dir())
            .unwrap_or_else(|e| panic!("read {}: {e}", example_profile_dir().display()))
    }

    /// A profile read from another directory laid out like `profiles/example/`.
    pub fn from_dir(dir: &Path) -> io::Result<Self> {
        let mut files = BTreeMap::new();
        read_dir_files(dir, "", &mut files)?;
        let mut b = ProfileBuilder::default();
        for (rel, text) in files {
            if let Some(t) = rel.strip_prefix("templates/") {
                b.templates.insert(t.to_string(), text);
            } else if rel.ends_with(".toml") {
                let table: toml::Table = toml::from_str(&text).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("{rel}: {e}"))
                })?;
                b.tables.insert(rel, table);
            }
        }
        Ok(b)
    }

    /// Sets one value: `set("profile.toml", "watch.herdr_socket", path.into())`. Quote a key
    /// that holds dots: `set("policy.toml", "levels.\"session.start\"", "auto".into())`.
    /// Missing tables are created; a non-table in the way is replaced.
    pub fn set(mut self, file: &str, dotted_key: &str, v: toml::Value) -> Self {
        let parts = split_key(dotted_key);
        let mut table = self.tables.entry(file.to_string()).or_default();
        let (last, path) = parts.split_last().expect("a key");
        for p in path {
            let entry = table
                .entry(p.clone())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if !entry.is_table() {
                *entry = toml::Value::Table(toml::Table::new());
            }
            table = entry.as_table_mut().expect("a table");
        }
        table.insert(last.clone(), v);
        self
    }

    /// Removes one value (no-op when absent).
    pub fn unset(mut self, file: &str, dotted_key: &str) -> Self {
        let parts = split_key(dotted_key);
        let (last, path) = parts.split_last().expect("a key");
        let mut table = match self.tables.get_mut(file) {
            Some(t) => t,
            None => return self,
        };
        for p in path {
            table = match table.get_mut(p).and_then(toml::Value::as_table_mut) {
                Some(t) => t,
                None => return self,
            };
        }
        table.remove(last);
        self
    }

    /// Replaces `templates/<rel>` with this text.
    pub fn template(mut self, rel: &str, text: &str) -> Self {
        self.templates.insert(rel.to_string(), text.to_string());
        self
    }

    /// The parsed table of one file, for assertions.
    pub fn table(&self, file: &str) -> Option<&toml::Table> {
        self.tables.get(file)
    }

    /// The text of one template, for assertions.
    pub fn template_text(&self, rel: &str) -> Option<&str> {
        self.templates.get(rel).map(String::as_str)
    }

    /// Settings every test needs: `[paths]` roots under `scratch` (repos, worktrees, notes),
    /// the first plan source under `scratch/notes/plans`, `web.port = 0`,
    /// `watch.herdr_socket` = the given socket, `watch.herdr_poll_ms = 250`, and
    /// `paths.artifacts_config` = a config file under `scratch` whose store lives under
    /// `scratch`, whose port is 0 and whose `[check].chrome` is `scratch/artifacts/chrome`, a
    /// file that is not a program (written by [`ProfileBuilder::write`]), and
    /// `sandbox.gh_token` and `linear.token` = `/bin/echo` of a made-up token, so a start in a
    /// dim or dark lane, or a test that turns Linear on, never asks the real keychain.
    pub fn for_tests(mut self, herdr_socket: &Path, scratch: &Path) -> Self {
        let s = |p: PathBuf| toml::Value::String(p.to_string_lossy().into_owned());
        let repos = scratch.join("repos");
        let worktrees = scratch.join("worktrees");
        let notes = scratch.join("notes").join("plans");
        let art = scratch.join("artifacts");
        let art_config = art.join("config.toml");
        self = self
            .set("profile.toml", "paths.repos_root", s(repos.clone()))
            .set("profile.toml", "paths.worktrees_root", s(worktrees.clone()))
            .set("profile.toml", "paths.worker_cwd", s(repos.clone()))
            .set(
                "profile.toml",
                "paths.write_roots",
                toml::Value::Array(vec![s(notes.clone())]),
            )
            .set(
                "profile.toml",
                "paths.artifacts_config",
                s(art_config.clone()),
            )
            .set("profile.toml", "web.port", toml::Value::Integer(0))
            .set(
                "profile.toml",
                "watch.herdr_socket",
                s(herdr_socket.to_path_buf()),
            )
            .set(
                "profile.toml",
                "watch.herdr_poll_ms",
                toml::Value::Integer(250),
            )
            .set("profile.toml", "sandbox.gh_token", test_token_source())
            .set("profile.toml", "linear.token", test_token_source());
        if let Some(plans) = self
            .tables
            .get_mut("profile.toml")
            .and_then(|t| t.get_mut("plans"))
            .and_then(toml::Value::as_array_mut)
        {
            for plan in plans.iter_mut().filter_map(toml::Value::as_table_mut) {
                plan.insert("path".into(), s(notes.clone()));
            }
        }
        let quote = |p: &Path| toml::Value::String(p.to_string_lossy().into_owned()).to_string();
        // The Library's page previews run the browser `[check].chrome` names. A test never
        // starts the real Chrome: this file is not a program, so making a preview fails at once
        // unless the test puts a fake browser there.
        let chrome = art.join("chrome");
        let config = format!(
            "# Written by herd-testkit: a store under the test's scratch dir, port 0.\n\
             [store]\nroot = {}\nstate = {}\n\n[history]\nmode = \"off\"\n\n[serve]\nport = 0\n\n\
             [check]\nchrome = {}\n",
            quote(&art.join("root")),
            quote(&art.join("state")),
            quote(&chrome),
        );
        self.extra.retain(|(p, _)| p != &art_config && p != &chrome);
        self.extra.push((art_config, config));
        self.extra.push((
            chrome,
            "not a browser: herd-testkit keeps tests off the real Chrome\n".into(),
        ));
        self.dirs
            .extend([repos, worktrees, notes, art.join("root"), art.join("state")]);
        self
    }

    /// `web.port = port` in `profile.toml` (after [`ProfileBuilder::for_tests`], which sets 0).
    pub fn web_port(self, port: u16) -> Self {
        self.set(
            "profile.toml",
            "web.port",
            toml::Value::Integer(i64::from(port)),
        )
    }

    /// Writes `<home>/profile/**` (and what `for_tests` names outside the home).
    pub fn write(&self, home: &Home) -> io::Result<()> {
        let dir = home.profile_dir();
        std::fs::create_dir_all(&dir)?;
        for (rel, table) in &self.tables {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let text = toml::to_string(table)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{rel}: {e}")))?;
            std::fs::write(path, text)?;
        }
        for (rel, text) in &self.templates {
            let path = dir.join("templates").join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, text)?;
        }
        for d in &self.dirs {
            std::fs::create_dir_all(d)?;
        }
        for (path, text) in &self.extra {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, text)?;
        }
        Ok(())
    }
}

/// `{ argv = ["/bin/echo", "herd-test-token"] }`: a token source that prints a made-up token.
fn test_token_source() -> toml::Value {
    let mut t = toml::Table::new();
    t.insert(
        "argv".into(),
        toml::Value::Array(vec!["/bin/echo".into(), "herd-test-token".into()]),
    );
    toml::Value::Table(t)
}
