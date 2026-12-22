//! Comments on an artifact go back to the session that made it, one message per burst.
//!
//! The owner comments on an artifact in the board's Library (`library.comment`, the owner on the
//! web only). The comment is kept in the artifacts store with its time and author
//! (`artifacts::comments`), so the Library shows the thread whether herd sent it or not.
//!
//! herd then waits until the artifact's comments have been quiet for `Timings::comment_quiet`
//! (30 s): one burst of comments makes one message. A burst that never goes quiet is sent anyway
//! once its first comment has waited [`MAX_WAIT_QUIETS`] quiet periods (5 minutes). It files that message as herdd through
//! the normal submit path, as a `message.post` to the open session that made the artifact: the
//! session's news, which it reads with `herd events`, and which herd's wake rule points a
//! resting session at under `decide()` like any other news. The message names every new comment
//! and the artifact's folder.
//!
//! When no open session herd started made the artifact, nothing is sent: the comment is marked
//! so in the store, and the Library says why. Comments herdd had not handed on when it stopped
//! are picked up again when it starts.
//!
//! A burst belongs to one artifact's thread (`artifacts::Thread`), not to its name: comments on
//! an artifact that went to the trash are never sent to the session of one made again under its
//! name.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use artifacts::comments::{clean_text, Comment, Delivery, Thread};
use artifacts::{Artifact, Key};
use herd_protocol::kinds::MESSAGE_MAX;
use herd_protocol::types::{CmdSubmitParams, LibraryCommentParams};
use herd_protocol::{format_ms, ActorKind, Channel, CommandKind, ErrorBody, ErrorCode, Ms};
use herd_store::model::Session;
use serde_json::{json, Map, Value};

use crate::library::{self, Content};
use crate::state::{lock, Shared};
use crate::wire::Caller;

/// Who wrote a comment made on the board.
pub(crate) const OWNER: &str = "owner";

// ------------------------------------------------------------------ the bursts

/// A burst is sent at the latest this many quiet periods after its first comment, even while
/// new comments keep coming: 10, so 5 minutes with the 30-second default.
pub(crate) const MAX_WAIT_QUIETS: Ms = 10;

/// The comments waiting for their artifact's quiet period to end, by thread.
#[derive(Debug, Default)]
pub(crate) struct Bursts {
    open: BTreeMap<Thread, Burst>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Burst {
    ids: Vec<String>,
    /// When the burst's first comment came.
    first: Ms,
    /// When the burst's newest comment came.
    last: Ms,
}

impl Bursts {
    /// Comment `id` of the thread `t` came at `now`: it joins the thread's burst, whose quiet
    /// period starts again.
    pub(crate) fn add(&mut self, t: &Thread, id: &str, now: Ms) {
        let b = self.open.entry(t.clone()).or_insert_with(|| Burst {
            ids: Vec::new(),
            first: now,
            last: now,
        });
        if !b.ids.iter().any(|x| x == id) {
            b.ids.push(id.to_string());
        }
        b.first = b.first.min(now);
        b.last = b.last.max(now);
    }

    /// The bursts due at `now`, taken out: each thread and its comments, in the order they
    /// came. A burst is due once it has been quiet for `quiet` ms, or once its first comment has
    /// waited `max_wait` ms, so a steady stream of comments is still sent.
    pub(crate) fn due(&mut self, now: Ms, quiet: Ms, max_wait: Ms) -> Vec<(Thread, Vec<String>)> {
        let ready: Vec<Thread> = self
            .open
            .iter()
            .filter(|(_, b)| {
                now.saturating_sub(b.last) >= quiet || now.saturating_sub(b.first) >= max_wait
            })
            .map(|(t, _)| t.clone())
            .collect();
        ready
            .into_iter()
            .filter_map(|t| self.open.remove(&t).map(|b| (t, b.ids)))
            .collect()
    }
}

// ------------------------------------------------------------------ the message

/// The text of the one message for a burst: the artifact, its folder and page, and each new
/// comment, numbered. Comments that would take it past the message limit are counted instead.
pub(crate) fn compose(path: &str, folder: &str, page: Option<&str>, new: &[Comment]) -> String {
    let n = new.len();
    let mut head = format!(
        "The owner left {} on the artifact you made, {path}.\nFolder: {}\n",
        if n == 1 {
            "a comment".to_string()
        } else {
            format!("{n} comments")
        },
        printable(folder)
    );
    if let Some(url) = page {
        head.push_str(&format!("Page: {url}\n"));
    }
    // Room for the line that counts the comments left out.
    let budget = MESSAGE_MAX.saturating_sub(80);
    let mut out = head;
    let mut shown = 0;
    for (i, c) in new.iter().enumerate() {
        let part = format!("\n{}. {}\n", i + 1, c.text);
        if out.len() + part.len() > budget {
            break;
        }
        out.push_str(&part);
        shown += 1;
    }
    if shown < n {
        let left = n - shown;
        out.push_str(&format!(
            "\n{} more {} on the board, in the Library.\n",
            left,
            if left == 1 {
                "comment is"
            } else {
                "comments are"
            }
        ));
    }
    cut(out.trim_end().to_string(), MESSAGE_MAX)
}

/// `text` with every control character but a newline written as `?`.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// `text` cut to at most `max` bytes on a character boundary.
fn cut(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

// ------------------------------------------------------------------ why nothing was sent

/// Why a comment was not sent, in words for the Library.
pub(crate) fn why_words(why: &str) -> String {
    match why {
        "ended" => "The session that made this artifact has ended, so herd sent it nothing.".into(),
        "no_session" => {
            "No session herd started made this artifact, so herd sent it nothing.".into()
        }
        "gone" => "The artifact was removed before herd sent the comment.".into(),
        other => format!("herd did not send it: {other}"),
    }
}

/// Why there is no open session to send the artifact's comments to: `ended` when herd knows a
/// session that made it, `no_session` when it knows none.
pub(crate) async fn why_not(shared: &Arc<Shared>, a: &Artifact) -> &'static str {
    let mut refs: Vec<(Option<String>, Option<String>, Option<String>)> = a
        .sessions()
        .iter()
        .map(|s| {
            let t = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_string);
            (
                t("herd"),
                t("harness").or_else(|| {
                    a.meta
                        .get("harness")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }),
                t("id"),
            )
        })
        .collect();
    if let Some(id) = a
        .meta
        .get("session")
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
    {
        let harness = a.meta.get("harness").and_then(Value::as_str);
        refs.push((None, harness.map(str::to_string), Some(id.to_string())));
    }
    let known = shared
        .store
        .read(move |v| {
            for (herd, harness, id) in &refs {
                if let Some(h) = herd {
                    if v.session(h)?.is_some() {
                        return Ok(true);
                    }
                }
                if let (Some(hn), Some(id)) = (harness, id) {
                    if v.session_by_harness_id(hn, id)?.is_some() {
                        return Ok(true);
                    }
                }
            }
            Ok::<_, herd_store::Error>(false)
        })
        .await
        .unwrap_or(false);
    if known {
        "ended"
    } else {
        "no_session"
    }
}

// ------------------------------------------------------------------ the thread for the board

/// One comment for the Library: as stored, with `state` (`waiting`, `sent` or `not_sent`) and,
/// when nothing was sent, a `note` saying why.
pub(crate) fn comment_json(c: &Comment) -> Value {
    let mut v = c.to_json();
    let (state, note) = match &c.delivery {
        None => ("waiting", Value::Null),
        Some(d) if d.sent => ("sent", Value::Null),
        Some(d) => (
            "not_sent",
            json!(why_words(d.why.as_deref().unwrap_or("unknown"))),
        ),
    };
    v["state"] = json!(state);
    v["note"] = note;
    v
}

// ------------------------------------------------------------------ library.comment

fn herdd() -> Caller {
    Caller {
        actor: ActorKind::Herdd,
        channel: Channel::Internal,
        session: None,
        ctx_mismatch: false,
        rule: None,
        cause: None,
        pane: None,
    }
}

fn store_failed(path: &str, e: artifacts::Error) -> ErrorBody {
    match e.code {
        artifacts::Code::NotFound => {
            ErrorBody::new(ErrorCode::NotFound, format!("no artifact {path}")).detail("path", path)
        }
        artifacts::Code::Usage => ErrorBody::bad_param("text", e.message),
        _ => ErrorBody::new(
            ErrorCode::Unavailable,
            format!("the artifacts store cannot be written: {}", e.message),
        )
        .detail("what", "artifacts"),
    }
}

/// `library.comment`: the owner's comment on an artifact, kept in the store. It waits for the
/// artifact's quiet period, or is marked not sent at once when no open session made the
/// artifact. The answer is the comment as the Library shows it.
pub(crate) async fn comment(
    shared: &Arc<Shared>,
    web: bool,
    p: LibraryCommentParams,
) -> Result<Value, ErrorBody> {
    if !web {
        return Err(ErrorBody::new(
            ErrorCode::BadRequest,
            "library.comment is served to the web app only",
        ));
    }
    let Some(content) = shared.content() else {
        return Err(ErrorBody::new(
            ErrorCode::Unavailable,
            "no artifacts store: set [paths].artifacts_config in profile.toml",
        )
        .detail("what", "artifacts"));
    };
    let Some(key) = Key::parse(&p.path) else {
        return Err(
            ErrorBody::new(ErrorCode::BadRequest, "path must be <category>/<slug>")
                .detail("param", "path"),
        );
    };
    let text = clean_text(&p.text).map_err(|why| ErrorBody::bad_param("text", why))?;
    let open = library::open_sessions(shared).await?;
    let c = content.clone();
    let k = key.clone();
    let (a, thread, mut made) = tokio::task::spawn_blocking(move || {
        let a = c.store.get(&k)?;
        let (thread, made) = c.store.add_comment(&k, OWNER, &text)?;
        Ok::<_, artifacts::Error>((a, thread, made))
    })
    .await
    .map_err(|_| ErrorBody::new(ErrorCode::Internal, "the comment was not written"))?
    .map_err(|e| store_failed(&p.path, e))?;
    if library::maker(&a, &open).is_some() {
        lock(&shared.comments).add(&thread, &made.id, shared.now());
    } else {
        let d = Delivery {
            at: format_ms(shared.now()),
            sent: false,
            why: Some(why_not(shared, &a).await.to_string()),
            ..Delivery::default()
        };
        let c = content.clone();
        let (ids, dd) = (vec![made.id.clone()], d.clone());
        let _ =
            tokio::task::spawn_blocking(move || c.store.note_delivery(&thread, &ids, &dd)).await;
        made.delivery = Some(d);
    }
    Ok(json!({ "comment": comment_json(&made) }))
}

// ------------------------------------------------------------------ the loop

/// Hands each burst on once it has been quiet for `comment_quiet`, or at the latest
/// [`MAX_WAIT_QUIETS`] quiet periods after its first comment.
pub(crate) async fn run(shared: Arc<Shared>) {
    let quiet = shared.timings.comment_quiet;
    let tick = (quiet / 4).clamp(Duration::from_millis(50), Duration::from_secs(1));
    let quiet_ms = Ms::try_from(quiet.as_millis()).unwrap_or(Ms::MAX);
    let max_wait_ms = quiet_ms.saturating_mul(MAX_WAIT_QUIETS);
    // The state folder whose left-over comments were picked up.
    let mut scanned: Option<std::path::PathBuf> = None;
    loop {
        tokio::time::sleep(tick).await;
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        let Some(content) = shared.content() else {
            continue;
        };
        let state = content.store.config().state.clone();
        if scanned.as_ref() != Some(&state) {
            scanned = Some(state);
            let store = content.store.clone();
            let left = tokio::task::spawn_blocking(move || store.undelivered())
                .await
                .unwrap_or_default();
            let now = shared.now();
            let mut b = lock(&shared.comments);
            for (thread, ids) in left {
                for id in ids {
                    b.add(&thread, &id, now);
                }
            }
        }
        let due = lock(&shared.comments).due(shared.now(), quiet_ms, max_wait_ms);
        for (thread, ids) in due {
            deliver(&shared, &content, &thread, &ids).await;
        }
    }
}

/// One burst: the comments `ids` of the thread `t` that have not been handed on, in one
/// `message.post` to the open session that made its artifact, or marked not sent. An artifact
/// that went to the trash, even one made again under its name since, is `gone`.
async fn deliver(shared: &Arc<Shared>, content: &Arc<Content>, t: &Thread, ids: &[String]) {
    let Ok(open) = library::open_sessions(shared).await else {
        // The store could not be read: the burst waits for another quiet period.
        let now = shared.now();
        let mut b = lock(&shared.comments);
        for id in ids {
            b.add(t, id, now);
        }
        return;
    };
    let c = content.clone();
    let tt = t.clone();
    let Ok((art, thread)) = tokio::task::spawn_blocking(move || {
        (
            c.store.get(&tt.key).ok().filter(|a| Thread::of(a) == tt),
            c.store.thread_comments(&tt).unwrap_or_default(),
        )
    })
    .await
    else {
        return;
    };
    let key = t.key.clone();
    let new: Vec<Comment> = thread
        .into_iter()
        .filter(|c| c.delivery.is_none() && ids.contains(&c.id))
        .collect();
    if new.is_empty() {
        return;
    }
    let at = format_ms(shared.now());
    let delivery = match art {
        None => Delivery {
            at,
            sent: false,
            why: Some("gone".into()),
            ..Delivery::default()
        },
        Some(a) => match library::maker(&a, &open).cloned() {
            None => Delivery {
                at,
                sent: false,
                why: Some(why_not(shared, &a).await.to_string()),
                ..Delivery::default()
            },
            Some(s) => post(shared, content, &key, &s, &new, at).await,
        },
    };
    let c = content.clone();
    let ids: Vec<String> = new.into_iter().map(|c| c.id).collect();
    let t = t.clone();
    let _ = tokio::task::spawn_blocking(move || c.store.note_delivery(&t, &ids, &delivery)).await;
}

/// The message itself: `message.post` to `s`, filed as herdd.
async fn post(
    shared: &Arc<Shared>,
    content: &Arc<Content>,
    key: &Key,
    s: &Session,
    new: &[Comment],
    at: String,
) -> Delivery {
    let folder = content.store.dir_path(key).to_string_lossy().into_owned();
    let page = content.page_url(key);
    let text = compose(&key.path(), &folder, Some(&page), new);
    let id = shared.new_command_id();
    let mut params = Map::new();
    params.insert("to".into(), json!(s.id));
    params.insert("text".into(), json!(text));
    let p = CmdSubmitParams {
        id: id.clone(),
        kind: CommandKind::MessagePost.as_str().to_string(),
        params,
        expires_at: None,
        wait_ms: None,
        dry_run: false,
    };
    let mut d = Delivery {
        at,
        to: Some(s.id.clone()),
        command: Some(id),
        ..Delivery::default()
    };
    match crate::submit::submit(shared, &herdd(), p, None).await {
        Ok(v) if v["command"]["status"] == "done" => d.sent = true,
        Ok(v) => {
            let status = v["command"]["status"].as_str().unwrap_or("refused");
            d.why = Some(match v["command"]["reason"].as_str() {
                Some(reason) => format!("the message was {status}: {reason}"),
                None => format!("the message was {status}"),
            });
        }
        Err(e) => d.why = Some(e.message),
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use herd_protocol::kinds::KindParams;

    /// The thread of `path`, named `name`.
    fn th(path: &str, name: &str) -> Thread {
        Thread {
            key: Key::parse(path).unwrap(),
            name: name.into(),
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// The 30-second quiet period and the 5-minute most a burst waits.
    const Q: Ms = 30_000;
    const MAX: Ms = 300_000;

    #[test]
    fn two_quick_comments_are_one_burst_once_quiet() {
        let w = th("reviews/widget", "00000000000000a1");
        let mut b = Bursts::default();
        b.add(&w, "k1", 1_000);
        b.add(&w, "k2", 6_000);
        b.add(&w, "k2", 6_500);
        assert!(
            b.due(35_999, Q, MAX).is_empty(),
            "quiet counts from the last comment"
        );
        assert_eq!(
            b.due(36_500, Q, MAX),
            [(w.clone(), ids(&["k1", "k2"]))],
            "one burst, each comment once"
        );
        assert!(b.due(100_000, Q, MAX).is_empty(), "taken out once");
    }

    #[test]
    fn each_artifact_has_its_own_burst_and_a_late_comment_starts_a_new_one() {
        let (one, two, x) = (
            th("a/one", "00000000000000a1"),
            th("b/two", "00000000000000b2"),
            th("c/x", "c__x"),
        );
        let mut b = Bursts::default();
        b.add(&one, "k1", 0);
        b.add(&two, "k2", 20_000);
        assert_eq!(b.due(30_000, Q, MAX), [(one.clone(), ids(&["k1"]))]);
        b.add(&one, "k3", 31_000);
        assert!(b.due(49_999, Q, MAX).is_empty());
        let due = b.due(61_000, Q, MAX);
        assert_eq!(
            due,
            [(one.clone(), ids(&["k3"])), (two.clone(), ids(&["k2"]))]
        );
        // A clock that steps back never makes a burst due early or panics.
        b.add(&x, "k4", 90_000);
        b.add(&x, "k5", 80_000);
        assert!(b.due(100_000, Q, MAX).is_empty());
        assert_eq!(b.due(120_000, Q, MAX).len(), 1);
    }

    #[test]
    fn a_burst_that_never_goes_quiet_is_sent_after_the_most_it_waits() {
        let w = th("reviews/widget", "00000000000000a1");
        let mut b = Bursts::default();
        // A comment every 20 seconds: never 30 seconds of quiet.
        let mut sent = Vec::new();
        for i in 0..40 {
            let now = i * 20_000;
            b.add(&w, &format!("k{i}"), now);
            sent.extend(b.due(now + 10_000, Q, MAX));
        }
        // The first burst, k0 to k15, goes at 310 s: 5 minutes after k0 came at 0.
        assert_eq!(sent.len(), 2, "{sent:?}");
        let first: Vec<String> = (0..16).map(|i| format!("k{i}")).collect();
        assert_eq!(sent[0], (w.clone(), first));
        // The next burst counts from its own first comment, k16 at 320 s.
        assert_eq!(sent[1].1.first().map(String::as_str), Some("k16"));
        assert_eq!(sent[1].1.len(), 16);
        // The rest go once quiet.
        let rest = b.due(780_000 + Q, Q, MAX);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].1.len(), 8);
    }

    #[test]
    fn a_remade_artifact_has_its_own_burst() {
        // The same name, two artifacts: their comments never share a message.
        let (old, new) = (
            th("reviews/widget", "00000000000000a1"),
            th("reviews/widget", "00000000000000b2"),
        );
        let mut b = Bursts::default();
        b.add(&old, "k1", 0);
        b.add(&new, "k2", 1_000);
        let due = b.due(40_000, Q, MAX);
        assert_eq!(due, [(old, ids(&["k1"])), (new, ids(&["k2"]))]);
    }

    fn comment(id: &str, text: &str) -> Comment {
        Comment {
            id: id.into(),
            at: "2026-12-21T10:00:00Z".into(),
            author: OWNER.into(),
            text: text.into(),
            delivery: None,
        }
    }

    #[test]
    fn the_message_names_every_comment_and_the_folder() {
        let m = compose(
            "reviews/widget",
            "/store/reviews/widget",
            Some("http://localhost:4848/a/reviews/widget/"),
            &[
                comment("k1", "Make the header smaller."),
                comment("k2", "The legend\noverlaps."),
            ],
        );
        assert_eq!(
            m,
            "The owner left 2 comments on the artifact you made, reviews/widget.\n\
             Folder: /store/reviews/widget\n\
             Page: http://localhost:4848/a/reviews/widget/\n\
             \n1. Make the header smaller.\n\
             \n2. The legend\noverlaps."
        );
        let one = compose("a/b", "/s/a/b", None, &[comment("k1", "ok")]);
        assert!(one.starts_with(
            "The owner left a comment on the artifact you made, a/b.\nFolder: /s/a/b\n\n1. ok"
        ));
        assert_eq!(
            compose("a/b", "/s/\u{1b}x", None, &[comment("k", "y")])
                .lines()
                .nth(1),
            Some("Folder: /s/?x")
        );
    }

    #[test]
    fn a_burst_too_long_for_one_message_counts_the_rest() {
        let long = "x".repeat(4000);
        let cs: Vec<Comment> = (0..4).map(|i| comment(&format!("k{i}"), &long)).collect();
        let m = compose("a/b", "/s/a/b", None, &cs);
        assert!(m.len() <= MESSAGE_MAX, "{}", m.len());
        assert!(m.contains("\n1. ") && m.contains("\n2. ") && !m.contains("\n3. "));
        assert!(
            m.ends_with("2 more comments are on the board, in the Library."),
            "{}",
            &m[m.len() - 80..]
        );
        herd_protocol::kinds::MessagePost {
            to: "s_x".into(),
            text: m,
        }
        .validate()
        .expect("a valid message.post");
    }

    #[test]
    fn every_comment_has_a_state_and_a_note_when_nothing_was_sent() {
        let mut c = comment("k1", "<b>hi</b>");
        assert_eq!(comment_json(&c)["state"], "waiting");
        assert_eq!(
            comment_json(&c)["text"],
            "<b>hi</b>",
            "text as it is: the board shows it as text"
        );
        c.delivery = Some(Delivery {
            sent: false,
            why: Some("ended".into()),
            ..Delivery::default()
        });
        let v = comment_json(&c);
        assert_eq!(v["state"], "not_sent");
        assert!(v["note"].as_str().unwrap().contains("has ended"));
        c.delivery = Some(Delivery {
            sent: true,
            to: Some("s_1".into()),
            ..Delivery::default()
        });
        assert_eq!(comment_json(&c)["state"], "sent");
        assert_eq!(comment_json(&c)["note"], Value::Null);
    }
}
