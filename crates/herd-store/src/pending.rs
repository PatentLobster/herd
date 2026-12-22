//! The answer to a store call: a value that arrives later.
//!
//! A [`Pending`] is both a `Future` (await it in any async runtime; the
//! store thread wakes the task) and a blocking handle (`wait`). The crate
//! needs no async runtime for either.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crate::error::Error;

struct State<V> {
    value: Option<V>,
    waker: Option<Waker>,
    sender_gone: bool,
}

struct Slot<V> {
    state: Mutex<State<V>>,
    ready: Condvar,
}

/// A result on its way from a store thread. `E` is the caller's error type;
/// store errors convert into it.
#[must_use = "a Pending does nothing until it is awaited or waited on"]
pub struct Pending<T, E = Error> {
    slot: Arc<Slot<Result<T, E>>>,
}

pub(crate) struct Completer<T, E = Error> {
    slot: Arc<Slot<Result<T, E>>>,
}

pub(crate) fn pending<T, E>() -> (Completer<T, E>, Pending<T, E>) {
    let slot = Arc::new(Slot {
        state: Mutex::new(State {
            value: None,
            waker: None,
            sender_gone: false,
        }),
        ready: Condvar::new(),
    });
    (Completer { slot: slot.clone() }, Pending { slot })
}

fn lock<V>(slot: &Slot<V>) -> std::sync::MutexGuard<'_, State<V>> {
    // A poisoned lock only means another thread panicked while holding it;
    // the state itself is always consistent.
    slot.state.lock().unwrap_or_else(|e| e.into_inner())
}

impl<T, E> Completer<T, E> {
    /// True when nobody holds the other end any more.
    pub(crate) fn is_abandoned(&self) -> bool {
        Arc::strong_count(&self.slot) == 1
    }

    pub(crate) fn complete(self, value: Result<T, E>) {
        let waker = {
            let mut st = lock(&self.slot);
            st.value = Some(value);
            st.waker.take()
        };
        self.slot.ready.notify_all();
        if let Some(w) = waker {
            w.wake();
        }
        // Drop runs next and finds the value in place.
    }
}

impl<T, E> Drop for Completer<T, E> {
    fn drop(&mut self) {
        let waker = {
            let mut st = lock(&self.slot);
            st.sender_gone = true;
            st.waker.take()
        };
        self.slot.ready.notify_all();
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl<T, E: From<Error>> Pending<T, E> {
    /// A result that is already there.
    pub(crate) fn ready(value: Result<T, E>) -> Pending<T, E> {
        let (tx, rx) = pending();
        tx.complete(value);
        rx
    }

    /// Blocks the calling thread until the result is there. Do not call
    /// this on an async executor thread: await the `Pending` instead.
    pub fn wait(self) -> Result<T, E> {
        let mut st = lock(&self.slot);
        loop {
            if let Some(v) = st.value.take() {
                return v;
            }
            if st.sender_gone {
                return Err(Error::Closed.into());
            }
            st = self.slot.ready.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// As `wait`, but gives the handle back if nothing arrived in time.
    pub fn wait_timeout(self, timeout: Duration) -> Result<Result<T, E>, Pending<T, E>> {
        let deadline = Instant::now() + timeout;
        {
            let mut st = lock(&self.slot);
            loop {
                if let Some(v) = st.value.take() {
                    return Ok(v);
                }
                if st.sender_gone {
                    return Ok(Err(Error::Closed.into()));
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, _) = self
                    .slot
                    .ready
                    .wait_timeout(st, deadline - now)
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
            }
        }
        Err(self)
    }
}

impl<T, E: From<Error>> Future for Pending<T, E> {
    type Output = Result<T, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut st = lock(&self.slot);
        if let Some(v) = st.value.take() {
            return Poll::Ready(v);
        }
        if st.sender_gone {
            return Poll::Ready(Err(Error::Closed.into()));
        }
        st.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    struct CountWake(AtomicUsize);
    impl Wake for CountWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn blocking_wait_gets_the_value() {
        let (tx, rx) = pending::<u32, Error>();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            tx.complete(Ok(7));
        });
        assert_eq!(rx.wait().unwrap(), 7);
        t.join().unwrap();
    }

    #[test]
    fn a_dropped_sender_is_closed_not_a_hang() {
        let (tx, rx) = pending::<u32, Error>();
        drop(tx);
        assert!(matches!(rx.wait(), Err(Error::Closed)));
    }

    #[test]
    fn poll_registers_a_waker_and_is_woken_once_ready() {
        let (tx, mut rx) = pending::<u32, Error>();
        let wake = Arc::new(CountWake(AtomicUsize::new(0)));
        let waker = Waker::from(wake.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut rx).poll(&mut cx).is_pending());
        assert_eq!(wake.0.load(Ordering::SeqCst), 0);
        tx.complete(Ok(9));
        assert_eq!(wake.0.load(Ordering::SeqCst), 1);
        match Pin::new(&mut rx).poll(&mut cx) {
            Poll::Ready(Ok(9)) => {}
            _ => panic!("expected the value"),
        }
    }

    #[test]
    fn wait_timeout_gives_the_handle_back() {
        let (tx, rx) = pending::<u32, Error>();
        let rx = match rx.wait_timeout(Duration::from_millis(10)) {
            Err(rx) => rx,
            Ok(_) => panic!("nothing was sent yet"),
        };
        tx.complete(Ok(1));
        assert_eq!(
            rx.wait_timeout(Duration::from_secs(5))
                .ok()
                .unwrap()
                .unwrap(),
            1
        );
    }
}
