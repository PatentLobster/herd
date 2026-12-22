//! Folder signatures and the reload token.
//!
//! A token is `<tag>-<file count>-<newest file time>`: the folder signature v1 used, behind a
//! tag that belongs to one artifact: the first 32 hex digits of SHA-256 over 16 random bytes made
//! when the process started and `<category>/<slug>`. A page of artifact A carries A's tag, which
//! says nothing about any other name: with it, a request for B gets the same picture at once
//! whether B exists or not. A website without a page's token learns neither that an artifact
//! exists nor when it changes.

use crate::paths::{Dir, Kind};
use crate::store::{Key, Store};
use crate::util;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// File count and newest modification time (ns) below `dir`. Dot folders are left out; a link
/// is counted as itself and never followed.
pub fn signature(dir: &Dir) -> (u64, i128) {
    fn walk(dir: &Dir, acc: &mut (u64, i128), depth: u32) {
        if depth > 64 {
            return;
        }
        for name in dir.names().unwrap_or_default() {
            match dir.stat(&name) {
                Ok(Some(s)) if s.kind == Kind::Dir => {
                    if !name.starts_with('.') {
                        if let Ok(sub) = dir.open_dir(&name) {
                            walk(&sub, acc, depth + 1);
                        }
                    }
                }
                Ok(Some(s)) => {
                    acc.0 += 1;
                    acc.1 = acc.1.max(s.mtime_ns);
                }
                _ => {}
            }
        }
    }
    let mut acc = (0, 0);
    walk(dir, &mut acc, 0);
    acc
}

/// File count and newest file time (ns) of a folder.
pub type Sig = (u64, i128);

pub struct Watch {
    /// 16 random bytes, as hex; never sent anywhere.
    secret: String,
    /// The last signature per folder (`None`: not there), so that many waiting pages share one
    /// scan per second.
    seen: Mutex<HashMap<Key, (Instant, Option<Sig>)>>,
}

impl Watch {
    pub fn new() -> std::io::Result<Watch> {
        Ok(Watch { secret: util::hex(&util::random_bytes::<16>()?), seen: Mutex::new(HashMap::new()) })
    }

    /// The signature of `key`'s folder; `None` when it does not exist. A value younger than
    /// `max_age` is reused.
    pub fn signature(&self, store: &Store, key: &Key, max_age: Duration) -> Option<Sig> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, sig)) = seen.get(key) {
            if at.elapsed() < max_age {
                return *sig;
            }
        }
        let sig = store.open_artifact(key).ok().map(|(dir, _)| signature(&dir));
        if seen.len() > 4096 {
            seen.clear();
        }
        seen.insert(key.clone(), (Instant::now(), sig));
        sig
    }

    /// The tag of one artifact: 32 hex digits that only this process can make.
    fn tag(&self, key: &Key) -> String {
        let mut text = self.secret.clone().into_bytes();
        text.extend_from_slice(key.path().as_bytes());
        util::hex(&util::sha256(&text)[..16])
    }

    pub fn token_for(&self, key: &Key, sig: Sig) -> String {
        format!("{}-{}-{}", self.tag(key), sig.0, sig.1)
    }

    /// The token a page of `key` gets right now.
    pub fn token(&self, store: &Store, key: &Key) -> String {
        self.token_for(key, self.signature(store, key, Duration::ZERO).unwrap_or((0, 0)))
    }

    /// Whether `token` starts with the tag of `key`. Compared without leaving early, and without
    /// touching the disk, so every other token costs the same, for any name.
    pub fn knows_tag(&self, key: &Key, token: &str) -> bool {
        let given = token.split('-').next().unwrap_or("");
        util::same_bytes(given.as_bytes(), self.tag(key).as_bytes())
    }
}
