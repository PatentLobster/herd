//! Notices sent out (profile.md section 2, `[notices]`): while the approved `profile.toml`
//! names a program, herdd gives it every notice herd raises, one run per notice, in the
//! bridge's shape (cli.md section 6), so the owner's assistant or a webhook hears what the
//! board shows. Off by default.
//!
//! - **Each notice once.** herdd keeps its place in the log as the consumer `herdd:notices`,
//!   and moves it past a batch before the batch goes out: a notice is given at most once,
//!   also across a restart. The first time the program is named the place starts at the head,
//!   so history never goes out; while none is named the place moves on with the log, so what
//!   was raised meanwhile never goes out later.
//! - **Never blocks herd.** A batch runs in a task of its own, one notice at a time, oldest
//!   first, and the next pass reads on only once it ends. A program that fails or runs past
//!   its `timeout_s` is noted once per kind of failure while herdd runs (a notice of kind
//!   `notices`, which is never given to the program, so it can't feed itself), and the
//!   next notice goes out as usual. Taking the program out of the profile applies at once:
//!   the next notice of a batch finds none and the batch ends.
//! - **Read only.** The program gets the notice and nothing else from herd, and herd reads
//!   nothing back: no answer of the program changes herd's state.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use herd_profile::ActiveProfile;
use herd_protocol::act::NoticeSent;
use herd_protocol::types::Notice;
use herd_protocol::{Cursor, EventKind};
use herd_store::model::{EventFilter, EventQuery, Origin};

use crate::state::Shared;

/// The consumer that holds the notice program's place in the log.
pub(crate) const CURSOR: &str = "herdd:notices";

/// The most notices one pass gives the program; the rest wait for the next pass.
const BATCH: usize = 50;

/// The kind of herd's own notice about the program, never given to it.
pub(crate) const KIND: &str = "notices";

/// One pass of the rules loop: reads the notices after herdd's place, moves the place past
/// them, and gives them to the program in the background.
pub(crate) async fn pass(shared: &Arc<Shared>, profile: &ActiveProfile) {
    if shared.noticing.load(Ordering::SeqCst) {
        return;
    }
    let Some(exec) = shared.executor().cloned() else {
        return;
    };
    let on = profile.acked
        && profile
            .profile
            .as_ref()
            .is_some_and(|p| !p.notices.argv.is_empty());
    let read = shared
        .store
        .read(move |v| {
            let head = v.head()?;
            let Some(c) = v.consumer(CURSOR)? else {
                // Never on: nothing to keep. On for the first time: from the head.
                return Ok(on.then(|| (Vec::new(), head)));
            };
            let at = Cursor {
                epoch: c.epoch,
                seq: c.seq,
            };
            if !on {
                return Ok((at != head).then(|| (Vec::new(), head)));
            }
            let q = EventQuery::after(at.clone())
                .limit(BATCH)
                .filter(EventFilter {
                    kinds: vec![EventKind::NoticeRaised.as_str().to_string()],
                    ..EventFilter::default()
                });
            match v.events(&q) {
                Ok(page) => Ok((page.next != at).then_some((page.events, page.next))),
                // A place from another epoch, or pruned: on from the head.
                Err(herd_store::Error::Gap(_)) => Ok(Some((Vec::new(), head))),
                Err(e) => Err(e),
            }
        })
        .await;
    let Ok(Some((events, next))) = read else {
        return;
    };
    let saved = shared
        .store
        .write(Origin::herdd(), move |tx| tx.save_cursor(CURSOR, &next))
        .await;
    if saved.is_err() {
        return;
    }
    let epoch = shared.store.identity().epoch.clone();
    let name = shared.store.identity().profile.clone();
    let notices: Vec<Notice> = events
        .iter()
        .filter_map(|e| Notice::from_event(&crate::wire::event(e, &epoch, &name)))
        .filter(|n| n.kind != KIND)
        .collect();
    if notices.is_empty() {
        return;
    }
    shared.noticing.store(true, Ordering::SeqCst);
    let s = shared.clone();
    tokio::spawn(async move {
        for n in notices {
            let input = serde_json::to_value(&n).unwrap_or_default();
            match exec.give_notice(input).await {
                NoticeSent::Sent => {}
                NoticeSent::Off | NoticeSent::Stopped => break,
                NoticeSent::Failed { error, why } => {
                    s.notice_once(
                        &format!("notices:{error}"),
                        KIND,
                        format!(
                            "herd could not give a notice to the program [notices] names in \
                             profile.toml, and goes on with the next one: {why}"
                        ),
                    )
                    .await;
                }
            }
        }
        s.noticing.store(false, Ordering::SeqCst);
    });
}
