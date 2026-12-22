//! Comments on an artifact: the owner's notes about it, with time and author, and what became
//! of them. They live in the state folder, outside the folder an agent publishes into: never
//! served, never part of a page, never committed.
//!
//! A thread belongs to one artifact, not to its name. `new` gives each artifact an `id` in its
//! `meta.json`, and its thread is `STATE/comments/<id>.jsonl`. An artifact made again under a
//! name whose old artifact went to the trash has another id, so it starts with no comments; the
//! old thread stays with the trashed artifact and comes back if it is restored. An artifact made
//! before ids were recorded keeps its thread by name, `STATE/comments/<category>__<slug>.jsonl`.
//!
//! The file is append-only, one JSON object per line, each written with a single `write` on a
//! file opened for appending (as `log.jsonl` is), so two writers do not mix their lines:
//!
//! - `{"comment": {"id", "path", "at", "author", "text"}}`
//! - `{"delivery": {"ids": [...], "path", "at", "sent", "to", "command", "why"}}`: what the
//!   program that hands comments on (herd) did with some comments. A later delivery of the
//!   same comment wins.
//!
//! A line that cannot be read is skipped. The file is opened without following a link.

use crate::error::{Code, Error, Result};
use crate::store::{is_artifact_id, Artifact, Key, Store};
use crate::util;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

/// The longest comment, in bytes.
pub const TEXT_LIMIT: usize = 4096;
/// The most a comments file is read; the rest is left out.
const FILE_LIMIT: u64 = 4 << 20;

/// One comment and, once there is one, what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub at: String,
    pub author: String,
    pub text: String,
    pub delivery: Option<Delivery>,
}

/// What became of a comment: handed to a session (`sent`), or kept back and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delivery {
    pub at: String,
    pub sent: bool,
    /// The session it went to.
    pub to: Option<String>,
    /// The id of the message that carried it.
    pub command: Option<String>,
    /// Why it was not sent.
    pub why: Option<String>,
}

impl Comment {
    pub fn to_json(&self) -> Value {
        let delivery = self.delivery.as_ref().map_or(
            Value::Null,
            |d| json!({"at": d.at, "sent": d.sent, "to": d.to, "command": d.command, "why": d.why}),
        );
        json!({"id": self.id, "at": self.at, "author": self.author, "text": self.text, "delivery": delivery})
    }
}

/// A comment's text as stored: trimmed, 1 to [`TEXT_LIMIT`] bytes, no control characters but
/// line breaks. `Err` says what is wrong.
pub fn clean_text(text: &str) -> std::result::Result<String, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("a comment needs some text".into());
    }
    if t.len() > TEXT_LIMIT {
        return Err(format!("a comment is at most {TEXT_LIMIT} bytes, this one is {}", t.len()));
    }
    if t.chars().any(|c| c.is_control() && c != '\n') {
        return Err("a comment holds no control characters but line breaks".into());
    }
    Ok(t.to_string())
}

fn author_ok(author: &str) -> bool {
    !author.is_empty() && author.len() <= 200 && !author.chars().any(char::is_control)
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// The thread of one artifact: its name, and the file its comments are in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Thread {
    /// The artifact's name when the thread was found.
    pub key: Key,
    /// The file's name without `.jsonl`: the artifact's id, or `<category>__<slug>` for an
    /// artifact made before ids were recorded.
    pub name: String,
}

impl Thread {
    /// The thread of `a`.
    pub fn of(a: &Artifact) -> Thread {
        Thread { key: a.key.clone(), name: a.id().map_or_else(|| a.key.flat(), str::to_string) }
    }
}

impl Store {
    fn comments_dir(&self) -> PathBuf {
        self.config().state.join("comments")
    }

    /// The file of the thread `t`.
    pub fn comments_file(&self, t: &Thread) -> PathBuf {
        self.comments_dir().join(format!("{}.jsonl", t.name))
    }

    /// The thread of the artifact `key`, which must exist.
    pub fn thread(&self, key: &Key) -> Result<Thread> {
        Ok(Thread::of(&self.get(key)?))
    }

    fn append_line(&self, t: &Thread, line: &Value) -> Result<()> {
        let dir = self.comments_dir();
        std::fs::create_dir_all(&dir).map_err(|e| Error::io(format!("cannot create {}", dir.display()), &e))?;
        let path = self.comments_file(t);
        let mut bytes = serde_json::to_vec(line).map_err(|e| Error::new(Code::Io, e.to_string()))?;
        bytes.push(b'\n');
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| Error::io(format!("cannot open {}", path.display()), &e))?;
        file.write_all(&bytes).map_err(|e| Error::io(format!("cannot write {}", path.display()), &e))
    }

    /// Add a comment by `author` to the artifact `key`, which must exist. Returns the thread it
    /// went to with the comment.
    pub fn add_comment(&self, key: &Key, author: &str, text: &str) -> Result<(Thread, Comment)> {
        let text = clean_text(text).map_err(Error::usage)?;
        if !author_ok(author) {
            return Err(Error::usage(format!(
                "an author is 1 to 200 bytes without control characters, got {author:?}"
            )));
        }
        let thread = self.thread(key)?;
        let id = format!("k{}", util::hex(&util::random_bytes::<6>().map_err(|e| Error::io("no random bytes", &e))?));
        let at = util::now_iso();
        let line = json!({"comment": {"id": id, "path": key.path(), "at": at, "author": author, "text": text}});
        self.append_line(&thread, &line)?;
        Ok((thread, Comment { id, at, author: author.to_string(), text, delivery: None }))
    }

    /// Record what became of the comments `ids` of the thread `t`.
    pub fn note_delivery(&self, t: &Thread, ids: &[String], delivery: &Delivery) -> Result<()> {
        let line = json!({"delivery": {
            "ids": ids, "path": t.key.path(), "at": delivery.at, "sent": delivery.sent,
            "to": delivery.to, "command": delivery.command, "why": delivery.why,
        }});
        self.append_line(t, &line)
    }

    /// Every comment of the artifact now at `key`, oldest first. None, or no artifact, is an
    /// empty list.
    pub fn comments(&self, key: &Key) -> Result<Vec<Comment>> {
        match self.thread(key) {
            Ok(t) => self.thread_comments(&t),
            Err(e) if e.code == Code::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// Every comment of the thread `t`, oldest first, whether or not its artifact is still there.
    pub fn thread_comments(&self, t: &Thread) -> Result<Vec<Comment>> {
        let path = self.comments_file(t);
        let file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::io(format!("cannot read {}", path.display()), &e)),
        };
        let mut text = String::new();
        file.take(FILE_LIMIT)
            .read_to_string(&mut text)
            .map_err(|e| Error::io(format!("cannot read {}", path.display()), &e))?;
        Ok(parse(&text))
    }

    /// The comments no delivery was recorded for, by thread: what a program that hands them on
    /// had not done when it stopped. Only the threads of artifacts in the store now: a trashed
    /// artifact's comments wait for nobody.
    pub fn undelivered(&self) -> Vec<(Thread, Vec<String>)> {
        let Ok(names) = std::fs::read_dir(self.comments_dir()) else { return Vec::new() };
        let mut out = Vec::new();
        for entry in names.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".jsonl").filter(|s| !s.starts_with('.')) else { continue };
            let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
            let Some(key) = text.lines().find_map(|l| {
                let v: Value = serde_json::from_str(l).ok()?;
                Key::parse(v.get("comment")?.get("path")?.as_str()?)
            }) else {
                continue;
            };
            let Ok(live) = self.thread(&key) else { continue };
            let ours = if is_artifact_id(stem) { live.name == stem } else { live.name == stem && stem == key.flat() };
            if !ours {
                continue;
            }
            let waiting: Vec<String> =
                parse(&text).into_iter().filter(|c| c.delivery.is_none()).map(|c| c.id).collect();
            if !waiting.is_empty() {
                out.push((live, waiting));
            }
        }
        out.sort();
        out
    }
}

/// The comments of a file's text, with the latest delivery of each.
fn parse(text: &str) -> Vec<Comment> {
    let mut out: Vec<Comment> = Vec::new();
    for line in text.lines() {
        let Ok(Value::Object(v)) = serde_json::from_str::<Value>(line) else { continue };
        if let Some(c) = v.get("comment") {
            let (Some(id), Some(text)) = (str_of(c, "id"), str_of(c, "text")) else { continue };
            if out.iter().any(|x| x.id == id) {
                continue;
            }
            out.push(Comment {
                id,
                at: str_of(c, "at").unwrap_or_default(),
                author: str_of(c, "author").unwrap_or_default(),
                text,
                delivery: None,
            });
        } else if let Some(d) = v.get("delivery") {
            let Some(ids) = d.get("ids").and_then(Value::as_array) else { continue };
            let delivery = Delivery {
                at: str_of(d, "at").unwrap_or_default(),
                sent: d.get("sent").and_then(Value::as_bool).unwrap_or(false),
                to: str_of(d, "to"),
                command: str_of(d, "command"),
                why: str_of(d, "why"),
            };
            for id in ids.iter().filter_map(Value::as_str) {
                if let Some(c) = out.iter_mut().find(|c| c.id == id) {
                    c.delivery = Some(delivery.clone());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_trimmed_and_limited() {
        assert_eq!(clean_text("  hello\n  there  ").unwrap(), "hello\n  there");
        assert!(clean_text("tab\there").is_err());
        assert!(clean_text("   ").is_err());
        assert!(clean_text(&"x".repeat(TEXT_LIMIT)).is_ok());
        assert!(clean_text(&"x".repeat(TEXT_LIMIT + 1)).is_err());
        assert!(clean_text("bell \u{7}").is_err());
        assert!(clean_text("esc \u{1b}[2J").is_err());
    }

    #[test]
    fn deliveries_fold_into_their_comments_and_the_latest_wins() {
        let text = [
            r#"{"comment":{"id":"k1","path":"a/b","at":"t1","author":"owner","text":"one"}}"#,
            "not json",
            r#"{"comment":{"id":"k2","path":"a/b","at":"t2","author":"owner","text":"<b>two</b>"}}"#,
            r#"{"delivery":{"ids":["k1"],"at":"t3","sent":false,"why":"ended"}}"#,
            r#"{"delivery":{"ids":["k1","k2"],"at":"t4","sent":true,"to":"s_1","command":"c_1"}}"#,
            r#"{"comment":{"id":"k1","path":"a/b","at":"t9","author":"x","text":"again"}}"#,
        ]
        .join("\n");
        let cs = parse(&text);
        assert_eq!(cs.len(), 2, "a repeated id is the first one");
        assert_eq!((cs[0].text.as_str(), cs[1].text.as_str()), ("one", "<b>two</b>"));
        let d = cs[0].delivery.clone().unwrap();
        assert_eq!(
            (d.sent, d.to.as_deref(), d.command.as_deref(), d.at.as_str()),
            (true, Some("s_1"), Some("c_1"), "t4")
        );
        assert_eq!(cs[1].to_json()["delivery"]["sent"], true);
    }
}
