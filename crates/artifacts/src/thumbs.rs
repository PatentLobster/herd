//! Thumbnails for a library view: one small headless-browser screenshot
//! per artifact, made on demand by one worker and made again when the folder changes. The
//! browser writes the small picture itself (a half-scale 1280 by 800 window gives 640 by 400).
//!
//! The pictures are a cache in `STATE/thumbs/`. A page is loaded through the running server
//! with `?check=shot`, so nothing is added to it.

use crate::check::{browser, find_chrome, Profile};
use crate::paths::Dir;
use crate::serve::watch;
use crate::store::{Key, Store};
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

/// The first eight bytes of every PNG file.
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Default)]
struct State {
    queue: VecDeque<(Key, i128)>,
    pending: HashSet<Key>,
    /// The folder time at which making a thumbnail failed: not tried again until it changes.
    failed: HashMap<Key, i128>,
    /// The folder time each picture was made for: a folder whose newest file is dated in the
    /// future stays newer than its picture, and is not made again over and over.
    made: HashMap<Key, i128>,
    working: bool,
}

/// What is happening to one artifact's picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shot {
    /// The picture there is is as new as the folder.
    Ready,
    /// A new picture is waiting or being made.
    Making,
    /// Making it failed for the folder as it is now (or the folder is gone): not tried again
    /// until the folder changes.
    Failed,
}

/// One artifact's picture as a library view shows it ([`Thumbs::look`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The file time of the picture there is, even an old one, in milliseconds since the epoch:
    /// its version. None: no picture yet.
    pub version: Option<u64>,
    pub shot: Shot,
}

#[derive(Clone)]
pub struct Thumbs {
    store: Store,
    base: String,
    state: Arc<Mutex<State>>,
}

impl Thumbs {
    /// Pages are loaded from the address in the config.
    pub fn new(store: &Store) -> Thumbs {
        Thumbs::with_base(store, &store.config().base_url())
    }

    /// Pages are loaded from `base` (`http://localhost:<port>`), for a server on another port.
    pub fn with_base(store: &Store, base: &str) -> Thumbs {
        Thumbs { store: store.clone(), base: base.trim_end_matches('/').to_string(), state: Arc::default() }
    }

    /// `STATE/thumbs/<category>__<slug>.png`.
    pub fn file(&self, key: &Key) -> PathBuf {
        self.store.config().state.join("thumbs").join(format!("{}.png", key.flat()))
    }

    fn folder_time(&self, key: &Key) -> Option<i128> {
        self.store.open_artifact(key).ok().map(|(dir, _)| watch::signature(&dir).1)
    }

    fn picture_time(&self, key: &Key) -> Option<i128> {
        let modified = std::fs::metadata(self.file(key)).ok()?.modified().ok()?;
        Some(modified.duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128)
    }

    /// Whether the picture is missing or older than the newest file of the folder.
    pub fn is_stale(&self, key: &Key) -> bool {
        match (self.picture_time(key), self.folder_time(key)) {
            (Some(have), Some(newest)) => have < newest,
            (None, Some(_)) => true,
            (_, None) => false,
        }
    }

    /// The picture there is, even an old one; a new one is queued when it is stale.
    pub fn get(&self, key: &Key) -> Option<PathBuf> {
        if self.is_stale(key) {
            self.want(key);
        }
        let file = self.file(key);
        file.is_file().then_some(file)
    }

    /// The version of the picture there is and what is happening to it, for a library view.
    /// Like [`Thumbs::get`], a new picture is queued when the folder is newer than it.
    pub fn look(&self, key: &Key) -> Look {
        let newest = self.folder_time(key);
        let have = self.picture_time(key);
        if let Some(n) = newest {
            if have.is_none_or(|h| h < n) {
                self.want_at(key, n);
            }
        }
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let shot = if st.pending.contains(key) {
            Shot::Making
        } else if have.is_some() && newest.is_some() && st.failed.get(key) != newest.as_ref() {
            Shot::Ready
        } else {
            Shot::Failed
        };
        Look { version: have.map(|ns| (ns / 1_000_000) as u64), shot }
    }

    /// The bytes of the picture there is, for a server that hands it out: a regular file only
    /// (a link, a folder or a pipe at its name is refused), at most `limit` bytes, and only when
    /// it starts as a PNG does. None otherwise.
    pub fn read(&self, key: &Key, limit: u64) -> Option<Vec<u8>> {
        use std::io::Read;
        let dir = Dir::open_path(&self.store.config().state.join("thumbs")).ok()?;
        let file = dir.open_file(&format!("{}.png", key.flat())).ok()?;
        let mut data = Vec::new();
        file.take(limit + 1).read_to_end(&mut data).ok()?;
        (data.len() as u64 <= limit && data.starts_with(PNG_SIGNATURE)).then_some(data)
    }

    /// How many thumbnails are waiting or being made.
    pub fn pending(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pending.len()
    }

    fn want(&self, key: &Key) {
        if let Some(newest) = self.folder_time(key) {
            self.want_at(key, newest);
        }
    }

    fn want_at(&self, key: &Key, newest: i128) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.contains(key) || st.failed.get(key) == Some(&newest) {
            return;
        }
        if st.made.get(key) == Some(&newest) && self.file(key).is_file() {
            return;
        }
        st.pending.insert(key.clone());
        st.queue.push_back((key.clone(), newest));
        if !st.working {
            st.working = true;
            let me = self.clone();
            std::thread::spawn(move || me.work());
        }
    }

    /// The one worker. It ends when the queue is empty and is started again on demand.
    fn work(&self) {
        loop {
            let next = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let next = st.queue.pop_front();
                if next.is_none() {
                    st.working = false;
                }
                next
            };
            let Some((key, newest)) = next else { return };
            let made = self.make(&key);
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.pending.remove(&key);
            match made {
                Ok(()) => {
                    st.failed.remove(&key);
                    st.made.insert(key, newest);
                }
                Err(why) => {
                    eprintln!("{} thumbnail {}: {why}", crate::util::now_iso(), key.path());
                    st.failed.insert(key, newest);
                }
            }
        }
    }

    /// Make one thumbnail now: low priority, 90 s limit.
    pub fn make(&self, key: &Key) -> Result<(), String> {
        let chrome = find_chrome(self.store.config()).ok_or("no Chrome or Chromium found")?;
        let out = self.file(key);
        let dir = out.parent().ok_or("no thumbnail folder")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let profile = Profile::new("artifacts-thumb-").map_err(|e| e.to_string())?;
        let shot = profile.path().join("shot.png");
        let mut cmd = browser(&chrome, &profile.path().join("profile"), 5000);
        cmd.arg("--window-size=1280,800").arg("--force-device-scale-factor=0.5");
        cmd.arg(format!("--screenshot={}", shot.display()));
        cmd.arg(format!("{}/a/{}/{}/?check=shot", self.base, key.category, key.slug));
        // SAFETY: the closure runs in the child before exec and makes one system call.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                Ok(())
            });
        }
        crate::exec::run(&mut cmd, Duration::from_secs(90)).map_err(|e| e.to_string())?;
        if !shot.is_file() {
            return Err("the browser wrote no picture".into());
        }
        // Into the cache through a temporary name, so a reader never sees half a picture.
        let part = dir.join(format!("{}.png.part", key.flat()));
        std::fs::copy(&shot, &part).and_then(|_| std::fs::rename(&part, &out)).map_err(|e| e.to_string())
    }
}
