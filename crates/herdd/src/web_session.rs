//! The owner's web sign-ins outlive a herdd restart (wire.md section 11): every
//! session is kept in `state/web-sessions.json` as well as in memory, so a restart (an upgrade,
//! a launchd kickstart) signs no board tab out. A session still ends after the profile's
//! `session_days`, and `herd web signout` ends every one at once.
//!
//! The file holds only SHA-256 hashes of the cookie and of the write token, never the secrets:
//! a process that reads it learns nothing it can sign in with. It is a regular file with mode
//! 0600, written to a temporary name and renamed. herdd reads it only when it is a regular file
//! (not a link) owned by the owner of `state/` with no group or other permission; any other
//! file is ignored with a line on stderr, which signs the owner out (fail closed).

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use herd_protocol::{Home, Ms};
use serde::{Deserialize, Serialize};

/// A sign-in as herdd keeps it: cookie hash → (write token hash, expires at).
pub(crate) type Sessions = HashMap<String, (String, Ms)>;

/// The secret's hash as herdd keeps it (`sha256:<hex>`).
pub(crate) fn hash(secret: &str) -> String {
    herd_profile::ack::content_hash(secret.as_bytes())
}

/// `state/web-sessions.json`.
pub(crate) fn path(home: &Home) -> PathBuf {
    home.state_dir().join("web-sessions.json")
}

#[derive(Serialize, Deserialize)]
struct Saved {
    schema: u32,
    sessions: Vec<SavedSession>,
}

#[derive(Serialize, Deserialize)]
struct SavedSession {
    /// `sha256:<hex>` of the cookie value.
    cookie: String,
    /// `sha256:<hex>` of the write token.
    token: String,
    expires_at: Ms,
}

/// The sign-ins kept in `home`, without those that expired by `now`. A missing file is no
/// sign-in; a file herdd cannot trust or read is ignored with a line on stderr.
pub(crate) fn load(home: &Home, now: Ms) -> Sessions {
    let file = path(home);
    match read(home, &file) {
        Ok(Some(saved)) => saved
            .sessions
            .into_iter()
            .filter(|s| s.expires_at > now)
            .map(|s| (s.cookie, (s.token, s.expires_at)))
            .collect(),
        Ok(None) => Sessions::new(),
        Err(e) => {
            eprintln!(
                "herdd: ignoring {}: {e}; every board tab needs `herd web open` again",
                file.display()
            );
            Sessions::new()
        }
    }
}

fn read(home: &Home, file: &Path) -> io::Result<Option<Saved>> {
    let meta = match std::fs::symlink_metadata(file) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            why.to_string(),
        ))
    };
    if !meta.file_type().is_file() {
        return refuse("it is not a regular file");
    }
    if meta.mode() & 0o077 != 0 {
        return refuse("other users may read or write it (mode is not 0600)");
    }
    let owner = std::fs::metadata(home.state_dir())?.uid();
    if meta.uid() != owner {
        return refuse("it belongs to another user than state/");
    }
    let saved: Saved = serde_json::from_slice(&std::fs::read(file)?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if saved.schema != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("schema {} is not 0", saved.schema),
        ));
    }
    Ok(Some(saved))
}

/// Writes `sessions` to `state/web-sessions.json` (0600, through a temporary name).
pub(crate) fn save(home: &Home, sessions: &Sessions) -> io::Result<()> {
    let file = path(home);
    let tmp = file.with_extension("json.tmp");
    let mut list: Vec<SavedSession> = sessions
        .iter()
        .map(|(cookie, (token, at))| SavedSession {
            cookie: cookie.clone(),
            token: token.clone(),
            expires_at: *at,
        })
        .collect();
    list.sort_by(|a, b| (a.expires_at, &a.cookie).cmp(&(b.expires_at, &b.cookie)));
    let body = serde_json::to_vec_pretty(&Saved {
        schema: 0,
        sessions: list,
    })
    .map_err(io::Error::other)?;
    // A name left over (or planted) at the temporary name is removed, never written through.
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(&body)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, &file)
}

/// [`save`], with a line on stderr when it fails: the sign-in still works until herdd stops.
pub(crate) fn save_or_log(home: &Home, sessions: &Sessions) {
    if let Err(e) = save(home, sessions) {
        eprintln!(
            "herdd: cannot write {}: {e}; web sign-ins end when herdd stops",
            path(home).display()
        );
    }
}
