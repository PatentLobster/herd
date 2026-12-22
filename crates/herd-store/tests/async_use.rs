//! The handle is cheap to clone and usable from async code without
//! blocking an executor. No async runtime is needed for it, so this test
//! brings a twenty-line one.

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;
use std::time::{Duration, Instant};

use common::*;
use herd_store::model::*;
use herd_store::{Error, Store};

struct Unpark {
    thread: Thread,
    wakes: AtomicUsize,
}

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        self.thread.unpark();
    }
}

/// A single-threaded executor: polls, and parks until woken. Returns the
/// value and the longest time one poll took.
fn block_on<F: Future>(fut: F) -> (F::Output, Duration, usize) {
    let mut fut = Box::pin(fut);
    let unpark = Arc::new(Unpark {
        thread: std::thread::current(),
        wakes: AtomicUsize::new(0),
    });
    let waker = Waker::from(unpark.clone());
    let mut cx = Context::from_waker(&waker);
    let mut longest = Duration::ZERO;
    loop {
        let t = Instant::now();
        let polled = Pin::new(&mut fut).poll(&mut cx);
        longest = longest.max(t.elapsed());
        if let Poll::Ready(v) = polled {
            return (v, longest, unpark.wakes.load(Ordering::SeqCst));
        }
        std::thread::park();
    }
}

fn assert_handle<T: Clone + Send + Sync + 'static>() {}

#[test]
fn the_handle_is_clone_send_and_sync() {
    assert_handle::<Store>();
}

#[test]
fn awaiting_a_write_does_not_block_the_executor_thread() {
    let f = fixture();
    // Keep the writer thread busy for a while with an earlier job.
    let slow = f.store.write(Origin::herdd(), |tx| {
        std::thread::sleep(Duration::from_millis(300));
        tx.append_event(EventDraft::new(EventKind::NoticeRaised).field("text", "slow"))
    });
    let store = f.store.clone();
    let started = Instant::now();
    let (out, longest_poll, wakes) = block_on(async move {
        let e = store
            .write(Origin::herdd(), |tx| {
                tx.append_event(EventDraft::new(EventKind::NoticeRaised).field("text", "fast"))
            })
            .await?;
        let page = store.events(EventQuery::since(Since::Zero)).await?;
        Ok::<_, Error>((e, page))
    });
    let (e, page) = out.unwrap();
    // The write waited behind the slow job …
    assert!(started.elapsed() >= Duration::from_millis(250));
    // … but no poll did: each returned at once and the store woke the task.
    assert!(
        longest_poll < Duration::from_millis(100),
        "a poll blocked for {longest_poll:?}"
    );
    assert!(wakes >= 2, "woken {wakes} times");
    assert_eq!(e.seq, 2);
    assert_eq!(page.events.len(), 2);
    slow.wait().unwrap();
}

#[test]
fn many_tasks_on_many_threads_share_one_store() {
    let f = fixture();
    f.seed();
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let store = f.store.clone();
            std::thread::spawn(move || {
                for i in 0..25 {
                    let id = format!("c_many_{t}_{i:03}");
                    let (out, _, _) =
                        block_on(store.write(Origin::local(Channel::Socket), move |tx| {
                            let cmd = NewCommand::new(id, CommandKind::ItemReport, Decided::Done);
                            if tx.submit_command(cmd)?.is_new() {
                                tx.file_report("demo/a", "r")?;
                            }
                            Ok::<_, Error>(())
                        }));
                    out.unwrap();
                    let (item, _, _) = block_on(store.read(|v| v.item("demo/a")));
                    assert!(item.unwrap().is_some());
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let stats = f.store.stats().wait().unwrap();
    assert_eq!(stats.counts.commands, 200);
    assert_eq!(
        f.store.read(|v| v.reports("demo/a")).wait().unwrap().len(),
        200
    );
    // One writer: the events are a gapless sequence in commit order.
    let seqs: Vec<i64> = f.all_events().iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=seqs.len() as i64).collect::<Vec<_>>());
    assert!(f.store.verify().wait().unwrap().is_empty());
}

#[test]
fn after_close_every_call_answers_closed() {
    let f = fixture();
    let other = f.store.clone();
    f.store.clone().close();
    assert!(matches!(
        other.write(Origin::herdd(), |_| Ok::<(), Error>(())).wait(),
        Err(Error::Closed)
    ));
    assert!(matches!(
        other.read(|v| v.head()).wait(),
        Err(Error::Closed)
    ));
    assert!(matches!(
        other.backup(f.dir.path().join("b.db")).wait(),
        Err(Error::Closed)
    ));
    let (out, _, _) = block_on(other.stats());
    assert!(matches!(out, Err(Error::Closed)));
    assert_eq!(
        other
            .wait_for_events(&other.head())
            .wait()
            .unwrap_err()
            .wire_code(),
        "unavailable"
    );
}
