//! Time and randomness come in from outside, so tests are deterministic.
//!
//! The store never reads the system clock or the system's random source
//! directly: it asks the [`Clock`] and the [`Entropy`] it was opened with.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use crate::model::Ms;

pub trait Clock: Send + Sync + 'static {
    /// Unix milliseconds, UTC.
    fn now_ms(&self) -> Ms;
}

pub trait Entropy: Send + Sync + 'static {
    fn fill(&self, buf: &mut [u8]);
}

/// The system's wall clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> Ms {
        match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_millis() as Ms,
            Err(_) => 0,
        }
    }
}

/// The system's random source.
#[derive(Clone, Copy, Debug, Default)]
pub struct OsEntropy;

impl Entropy for OsEntropy {
    fn fill(&self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(256) {
            // SAFETY: the pointer and length describe `chunk`, which is a
            // valid writable buffer of at most 256 bytes (the limit of
            // getentropy).
            let rc = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
            assert_eq!(rc, 0, "the system's random source failed");
        }
    }
}

/// The owner's local time zone, as an offset from UTC at an instant: schedules (`at` with
/// `days`, `[digest].at`) fire in local time (profile.md sections 2 and 6), and the offset
/// changes with daylight saving time.
pub trait LocalZone: Send + Sync + 'static {
    /// Seconds east of UTC at `utc_ms`.
    fn offset_s(&self, utc_ms: Ms) -> i32;
}

/// The system's local time zone (`localtime_r`, which reads `TZ` or the system setting).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemZone;

impl LocalZone for SystemZone {
    fn offset_s(&self, utc_ms: Ms) -> i32 {
        let t: libc::time_t = utc_ms.div_euclid(1000) as libc::time_t;
        // SAFETY: an all-zero `tm` is a valid value of the plain C struct; `localtime_r` writes
        // only into it and reads only `t`, both alive for the call. It is the reentrant form.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::localtime_r(&t, &mut tm) };
        if r.is_null() {
            0
        } else {
            tm.tm_gmtoff as i32
        }
    }
}

/// A fixed offset (tests, and a host whose zone cannot be read).
#[derive(Clone, Copy, Debug, Default)]
pub struct FixedZone(pub i32);

impl LocalZone for FixedZone {
    fn offset_s(&self, _utc_ms: Ms) -> i32 {
        self.0
    }
}

/// A clock a test moves by hand.
#[derive(Debug)]
pub struct ManualClock(AtomicI64);

impl ManualClock {
    pub fn new(start_ms: Ms) -> ManualClock {
        ManualClock(AtomicI64::new(start_ms))
    }

    pub fn set(&self, ms: Ms) {
        self.0.store(ms, Ordering::SeqCst);
    }

    pub fn advance(&self, ms: Ms) -> Ms {
        self.0.fetch_add(ms, Ordering::SeqCst) + ms
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> Ms {
        self.0.load(Ordering::SeqCst)
    }
}

/// Not random at all: a counter. Every value a test sees is predictable.
#[derive(Debug, Default)]
pub struct CountingEntropy(AtomicU64);

impl CountingEntropy {
    pub fn new(start: u64) -> CountingEntropy {
        CountingEntropy(AtomicU64::new(start))
    }
}

impl Entropy for CountingEntropy {
    fn fill(&self, buf: &mut [u8]) {
        let n = self.0.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let bytes = n.to_be_bytes();
        let len = buf.len();
        for (i, b) in buf.iter_mut().enumerate() {
            // The counter sits in the last bytes of the buffer.
            let from_end = len - 1 - i;
            *b = if from_end < 8 { bytes[7 - from_end] } else { 0 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counting_entropy_counts() {
        let e = CountingEntropy::default();
        let mut a = [0u8; 4];
        e.fill(&mut a);
        assert_eq!(a, [0, 0, 0, 1]);
        e.fill(&mut a);
        assert_eq!(a, [0, 0, 0, 2]);
        let mut big = [9u8; 10];
        e.fill(&mut big);
        assert_eq!(big, [0, 0, 0, 0, 0, 0, 0, 0, 0, 3]);
    }

    #[test]
    fn os_entropy_differs() {
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        OsEntropy.fill(&mut a);
        OsEntropy.fill(&mut b);
        assert_ne!(a, b);
    }

    #[test]
    fn manual_clock_moves_only_by_hand() {
        let c = ManualClock::new(100);
        assert_eq!(c.now_ms(), 100);
        assert_eq!(c.advance(5), 105);
        c.set(7);
        assert_eq!(c.now_ms(), 7);
    }
}
