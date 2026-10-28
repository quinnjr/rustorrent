//! Bandwidth holder: owns the global download/upload rate limiters and a
//! per-torrent map, and hands out [`ThrottleHandle`]s that gate block I/O.
//!
//! A handle awaits its per-torrent limiter then the global limiter, so a
//! torrent's effective rate is bounded by both. The per-torrent map is keyed
//! by `normalize_info_hash` so a limit set under any spelling of a hash
//! reaches the engine that looks it up.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

use super::normalize_info_hash;
use super::rate_limiter::RateLimiter;

/// Per-torrent download/upload limiters.
struct TorrentLimiters {
    down: Arc<RateLimiter>,
    up: Arc<RateLimiter>,
}

/// Owns global limiters and the per-torrent map.
pub struct Bandwidth {
    global_down: Arc<RateLimiter>,
    global_up: Arc<RateLimiter>,
    per_torrent: RwLock<HashMap<String, TorrentLimiters>>,
}

/// A resolved pair of limiters (per-torrent + global) for one direction.
/// Cheap to clone; share across a torrent's peer tasks.
#[derive(Clone)]
pub struct ThrottleHandle {
    torrent: Arc<RateLimiter>,
    global: Arc<RateLimiter>,
}

impl ThrottleHandle {
    /// Wait until `n` bytes are permitted by both the per-torrent and the
    /// global limiter, then consume them.
    pub async fn consume(&self, n: u64) {
        self.torrent.acquire(n).await;
        self.global.acquire(n).await;
    }
}

impl Bandwidth {
    /// Create a holder with the given global rates (bytes/sec, 0 = unlimited).
    pub fn new(global_down_bps: u64, global_up_bps: u64) -> Arc<Bandwidth> {
        Arc::new(Bandwidth {
            global_down: Arc::new(RateLimiter::new(global_down_bps)),
            global_up: Arc::new(RateLimiter::new(global_up_bps)),
            per_torrent: RwLock::new(HashMap::new()),
        })
    }

    /// Update the global rates live (stable `Arc`s; existing handles see it).
    pub fn set_global(&self, down_bps: u64, up_bps: u64) {
        self.global_down.set_rate(down_bps);
        self.global_up.set_rate(up_bps);
    }

    /// Set a torrent's per-torrent rates (0 = inherit/unlimited). Mutates the
    /// existing limiters in place so running sessions pick up the change.
    pub async fn set_torrent(&self, info_hash: &str, down_bps: u64, up_bps: u64) {
        let key = normalize_info_hash(info_hash);
        let mut map = self.per_torrent.write().await;
        match map.get(&key) {
            Some(tl) => {
                tl.down.set_rate(down_bps);
                tl.up.set_rate(up_bps);
            }
            None => {
                map.insert(
                    key,
                    TorrentLimiters {
                        down: Arc::new(RateLimiter::new(down_bps)),
                        up: Arc::new(RateLimiter::new(up_bps)),
                    },
                );
            }
        }
    }

    /// Forget a torrent's limiters.
    pub async fn remove_torrent(&self, info_hash: &str) {
        let key = normalize_info_hash(info_hash);
        self.per_torrent.write().await.remove(&key);
    }

    /// Current (download, upload) per-torrent rates in bytes/sec; `(0, 0)` if
    /// no per-torrent limit is set.
    pub async fn torrent_rates(&self, info_hash: &str) -> (u64, u64) {
        let key = normalize_info_hash(info_hash);
        match self.per_torrent.read().await.get(&key) {
            Some(tl) => (tl.down.rate(), tl.up.rate()),
            None => (0, 0),
        }
    }

    /// Resolve the download handle for a torrent, creating an inherit (rate 0)
    /// entry if absent so the returned `Arc` stays identity-stable.
    pub async fn download_handle(&self, info_hash: &str) -> ThrottleHandle {
        let torrent = self.ensure_entry(info_hash).await.0;
        ThrottleHandle { torrent, global: self.global_down.clone() }
    }

    /// Resolve the upload handle for a torrent (see [`download_handle`]).
    pub async fn upload_handle(&self, info_hash: &str) -> ThrottleHandle {
        let torrent = self.ensure_entry(info_hash).await.1;
        ThrottleHandle { torrent, global: self.global_up.clone() }
    }

    /// Return clones of a torrent's (down, up) limiters, inserting an
    /// inherit entry if none exists.
    async fn ensure_entry(&self, info_hash: &str) -> (Arc<RateLimiter>, Arc<RateLimiter>) {
        let key = normalize_info_hash(info_hash);
        {
            let map = self.per_torrent.read().await;
            if let Some(tl) = map.get(&key) {
                return (tl.down.clone(), tl.up.clone());
            }
        }
        let mut map = self.per_torrent.write().await;
        let tl = map.entry(key).or_insert_with(|| TorrentLimiters {
            down: Arc::new(RateLimiter::new(0)),
            up: Arc::new(RateLimiter::new(0)),
        });
        (tl.down.clone(), tl.up.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, Instant};

    #[tokio::test]
    async fn set_and_get_torrent_rates_normalizes_key() {
        let bw = Bandwidth::new(0, 0);
        bw.set_torrent("ABCDEF", 1_000_000, 2_000_000).await;
        // Look up with a different-case spelling → same entry.
        let (d, u) = bw.torrent_rates("abcdef").await;
        assert_eq!((d, u), (1_000_000, 2_000_000));
    }

    #[tokio::test]
    async fn remove_torrent_clears_rates() {
        let bw = Bandwidth::new(0, 0);
        bw.set_torrent("aa", 5, 5).await;
        bw.remove_torrent("aa").await;
        assert_eq!(bw.torrent_rates("aa").await, (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn handle_consume_respects_tighter_global() {
        // Global down 1 MB/s, torrent unlimited.
        let bw = Bandwidth::new(1_000_000, 0);
        let h = bw.download_handle("aa").await;
        let start = Instant::now();
        let blocks = 2_000_000 / (16 * 1024);
        for _ in 0..blocks {
            h.consume(16 * 1024).await;
        }
        assert!(start.elapsed() >= Duration::from_secs_f64(0.9), "not throttled");
    }

    #[tokio::test]
    async fn set_torrent_updates_existing_in_place() {
        let bw = Bandwidth::new(0, 0);
        // Resolve a handle first (creates inherit entry), then set a rate.
        let _h = bw.download_handle("aa").await;
        bw.set_torrent("aa", 500, 600).await;
        assert_eq!(bw.torrent_rates("aa").await, (500, 600));
    }
}
