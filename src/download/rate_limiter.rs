//! Async token-bucket rate limiter.
//!
//! Gates block-level socket I/O so download/upload throughput stays within
//! a configured rate (bytes/sec). A rate of `0` means unlimited.
//!
//! The limiter is cheap to share across tasks (`Arc<RateLimiter>`); every
//! `acquire` call refills the bucket from elapsed time, so many concurrent
//! callers are capped in aggregate at the configured rate.

use std::sync::Mutex;
use tokio::time::{Duration, Instant};

/// Minimum bucket capacity, in bytes. Must be at least one BitTorrent
/// block (16 KiB); kept at 2× so a single oversized request still drains
/// in bounded time and never deadlocks.
pub const MIN_CAPACITY_BYTES: u64 = 32 * 1024;

/// How many seconds of tokens the bucket may hold (burst window).
const BURST_SECS: f64 = 1.0;

struct Bucket {
    /// Current rate in bytes/sec. `0.0` = unlimited.
    rate: f64,
    /// Maximum tokens the bucket can hold.
    capacity: f64,
    /// Currently available tokens (bytes). May go transiently negative
    /// when a single large `acquire` borrows ahead; repaid by refill.
    tokens: f64,
    /// Last time the bucket was refilled.
    last: Instant,
}

/// A token-bucket rate limiter. `0` rate means unlimited (no delay).
pub struct RateLimiter {
    inner: Mutex<Bucket>,
}

impl RateLimiter {
    /// Create a limiter at `rate_bytes_per_sec` (0 = unlimited).
    pub fn new(rate_bytes_per_sec: u64) -> RateLimiter {
        let rate = rate_bytes_per_sec as f64;
        let capacity = Self::capacity_for(rate);
        RateLimiter {
            inner: Mutex::new(Bucket {
                rate,
                capacity,
                tokens: capacity,
                last: Instant::now(),
            }),
        }
    }

    fn capacity_for(rate: f64) -> f64 {
        (rate * BURST_SECS).max(MIN_CAPACITY_BYTES as f64)
    }

    /// Current rate in bytes/sec (0 = unlimited).
    pub fn rate(&self) -> u64 {
        self.inner.lock().unwrap().rate as u64
    }

    /// Change the rate live (0 = unlimited). Recomputes capacity and clamps
    /// available tokens to the new capacity.
    pub fn set_rate(&self, rate_bytes_per_sec: u64) {
        let mut b = self.inner.lock().unwrap();
        b.rate = rate_bytes_per_sec as f64;
        b.capacity = Self::capacity_for(b.rate);
        if b.tokens > b.capacity {
            b.tokens = b.capacity;
        }
    }

    /// Wait until `n` bytes are permitted, then consume them.
    ///
    /// Returns immediately when the rate is unlimited (0). For a tight rate
    /// and a large `n`, sleeps for the time needed to accrue the tokens;
    /// `n` larger than the capacity is still admitted (drains in bounded
    /// time) rather than deadlocking.
    pub async fn acquire(&self, n: u64) {
        let n = n as f64;
        let sleep_for = {
            let mut b = self.inner.lock().unwrap();
            if b.rate <= 0.0 {
                return;
            }
            // Refill from elapsed time.
            let now = Instant::now();
            let elapsed = now.duration_since(b.last).as_secs_f64();
            b.last = now;
            b.tokens = (b.tokens + elapsed * b.rate).min(b.capacity);

            if b.tokens >= n {
                b.tokens -= n;
                None
            } else {
                let deficit = n - b.tokens;
                // Borrow the full amount now; the deficit is repaid by the
                // refill that accrues during the sleep below.
                b.tokens -= n;
                Some(Duration::from_secs_f64(deficit / b.rate))
            }
        };

        if let Some(d) = sleep_for {
            tokio::time::sleep(d).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn unlimited_does_not_block() {
        let l = RateLimiter::new(0);
        let start = Instant::now();
        for _ in 0..1000 {
            l.acquire(16 * 1024).await;
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn sustained_rate_is_capped() {
        let rate = 1_000_000; // 1 MB/s
        let l = RateLimiter::new(rate);
        let start = Instant::now();
        // consume 5 MB in 16 KiB blocks
        let blocks = 5_000_000 / (16 * 1024);
        for _ in 0..blocks {
            l.acquire(16 * 1024).await;
        }
        let secs = start.elapsed().as_secs_f64();
        // ~4s expected: 5 MB minus the 1 MB (1s) initial burst = 4 MB throttled
        // at 1 MB/s. Lower bound well above 0 proves throttling actually happened.
        assert!((3.0..=6.0).contains(&secs), "took {secs}s");
    }

    #[tokio::test(start_paused = true)]
    async fn oversized_block_completes() {
        let l = RateLimiter::new(100_000); // tiny cap
        l.acquire(1_000_000).await; // must return, not hang
    }

    #[tokio::test(start_paused = true)]
    async fn set_rate_to_zero_unblocks() {
        let l = RateLimiter::new(1_000);
        l.set_rate(0);
        let start = Instant::now();
        l.acquire(10_000_000).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}
