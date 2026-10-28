//! Download manager and BitTorrent protocol implementation

mod manager;
mod tracker;
mod protocol;
mod rate_limiter;
mod bandwidth;
pub mod dht;
pub mod engine;
pub mod download_engine;

pub use manager::{DownloadManager, AddTorrentResult, ReconcileReport, ReconcileStatus};
pub(crate) use manager::{MoveOutcome, MoveReadiness};
pub(crate) use manager::requeue_for_metadata_fetch;
#[allow(unused_imports)]
pub use manager::RestoreOutcome;
pub(crate) use manager::normalize_info_hash;
pub use tracker::TrackerClient;
pub use engine::SeedingEngine;
pub use dht::DhtNode;
pub use download_engine::{DownloadEngine, MetadataFetcher};
pub(crate) use bandwidth::{Bandwidth, ThrottleHandle};
use serde::{Deserialize, Serialize};

/// Configuration for downloads
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadConfig {
    /// Maximum concurrent downloads
    pub max_downloads: usize,
    /// Maximum connections per torrent
    pub max_peers_per_torrent: usize,
    /// Maximum total connections
    pub max_total_connections: usize,
    /// Download speed limit (bytes/sec, 0 = unlimited)
    pub download_limit: u64,
    /// Upload speed limit (bytes/sec, 0 = unlimited)
    pub upload_limit: u64,
    /// Port range for incoming connections
    pub port_range: (u16, u16),
    /// Enable DHT
    pub enable_dht: bool,
    /// Enable peer exchange
    pub enable_pex: bool,
    /// Enable local peer discovery
    pub enable_lpd: bool,
    /// Pre-allocate file space
    pub preallocate: bool,
    /// Verify hashes after download
    pub verify_on_complete: bool,
    /// Stop seeding once the share ratio reaches this value.
    /// 0.0 = disabled (seed forever). e.g. 1.5 = stop after uploading 150%
    /// of the torrent's downloaded size.
    #[serde(default)]
    pub seed_ratio_limit: f64,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            max_downloads: 100,
            max_peers_per_torrent: 50,
            max_total_connections: 200,
            download_limit: 0,
            upload_limit: 0,
            port_range: (6881, 6889),
            enable_dht: true,
            enable_pex: true,
            enable_lpd: true,
            preallocate: false,
            verify_on_complete: true,
            seed_ratio_limit: 0.0,
        }
    }
}

/// Download statistics
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadStats {
    pub total_downloaded: u64,
    pub total_uploaded: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub active_torrents: usize,
    pub total_peers: usize,
    pub total_seeds: usize,
}

/// Keep only `Normal` path components, dropping `..`, `.`, root, and prefix
/// components. This prevents an untrusted torrent from escaping the save
/// directory via `../` or absolute-path segments.
pub fn sanitize_relative_path(path: &std::path::Path) -> std::path::PathBuf {
    path.components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .collect()
}

/// Build the on-disk path for a torrent file entry, sanitizing every
/// untrusted component (both the torrent `name` and the per-file path) so
/// that no absolute or `../` segment can escape the save directory.
///
/// For multi-file torrents whose file path sanitizes to empty (e.g.
/// degenerate entries with only non-Normal components), fall back to
/// `save_path/<name>` — treating it like a single-file torrent.
pub fn resolve_file_path(
    save_path: &std::path::Path,
    name: &str,
    file_path: &std::path::Path,
    is_single: bool,
) -> std::path::PathBuf {
    let safe = sanitize_relative_path(file_path);
    // The torrent `name` is attacker-controlled and must never be joined raw:
    // an absolute name would discard `save_path` entirely, and `../` segments
    // would climb out of it. Sanitize it to a single relative component set.
    let safe_name = sanitize_relative_path(std::path::Path::new(name));
    let name_part: &std::path::Path = if safe_name.as_os_str().is_empty() {
        std::path::Path::new("_")
    } else {
        &safe_name
    };
    if is_single || safe.as_os_str().is_empty() {
        save_path.join(if safe.as_os_str().is_empty() { name_part } else { &safe })
    } else {
        save_path.join(name_part).join(&safe)
    }
}

/// Decode a hex info_hash string into 20 raw bytes.
///
/// Handles both normal 40-char hex hashes and double-encoded 80-char hashes
/// by normalizing first.
pub fn info_hash_to_bytes(hash: &str) -> Option<[u8; 20]> {
    let normalized = normalize_info_hash(hash);
    match hex::decode(&normalized) {
        Ok(v) if v.len() == 20 => {
            let mut arr = [0u8; 20];
            arr.copy_from_slice(&v);
            Some(arr)
        }
        _ => None,
    }
}

/// Events from the download system
#[derive(Debug, Clone)]
pub enum DownloadEvent {
    /// Torrent added
    TorrentAdded(String),
    /// Download started
    DownloadStarted(String),
    /// Progress update
    Progress { info_hash: String, progress: f64, speed: u64 },
    /// Download completed
    DownloadCompleted(String),
    /// Download error
    Error { info_hash: String, message: String },
    /// Peer connected
    PeerConnected { info_hash: String, peer_addr: String },
    /// Peer disconnected
    PeerDisconnected { info_hash: String, peer_addr: String },
    /// Hash check completed
    HashCheckCompleted { info_hash: String, valid: bool },
    /// Tracker announce response
    TrackerResponse { info_hash: String, peers: usize },
    /// Seeding stopped because share ratio limit was reached
    SeedRatioMet { info_hash: String, ratio: f64 },
}

#[cfg(test)]
mod tests {
    use super::resolve_file_path;
    use std::path::{Path, PathBuf};

    #[test]
    fn multi_file_name_cannot_escape_save_dir() {
        let save = Path::new("/downloads");
        // A hostile torrent name with traversal segments must stay under save.
        let p = resolve_file_path(save, "../../etc", Path::new("passwd"), false);
        assert!(p.starts_with("/downloads"), "escaped save dir: {}", p.display());
        assert_eq!(p, PathBuf::from("/downloads/etc/passwd"));
    }

    #[test]
    fn absolute_name_cannot_replace_save_dir() {
        let save = Path::new("/downloads");
        // An absolute name would otherwise discard `save` entirely via join().
        let p = resolve_file_path(save, "/etc", Path::new("file.txt"), false);
        assert!(p.starts_with("/downloads"), "escaped save dir: {}", p.display());
    }

    #[test]
    fn file_path_traversal_is_stripped() {
        let save = Path::new("/downloads");
        let p = resolve_file_path(save, "Show", Path::new("../../../etc/passwd"), false);
        assert!(p.starts_with("/downloads/Show"), "escaped: {}", p.display());
        assert_eq!(p, PathBuf::from("/downloads/Show/etc/passwd"));
    }

    #[test]
    fn empty_sanitized_name_falls_back() {
        let save = Path::new("/downloads");
        // A name that sanitizes to nothing must not produce `/downloads`.
        let p = resolve_file_path(save, "..", Path::new("data.bin"), false);
        assert_eq!(p, PathBuf::from("/downloads/_/data.bin"));
    }

    #[test]
    fn single_file_absolute_name_cannot_escape() {
        let save = Path::new("/downloads");
        // The single-file branch (is_single=true) joins the name directly —
        // an absolute or traversal name must still stay under save_path.
        let p = resolve_file_path(save, "/etc/passwd", Path::new(""), true);
        assert!(p.starts_with("/downloads"), "escaped: {}", p.display());
        assert_eq!(p, PathBuf::from("/downloads/etc/passwd"));

        let p2 = resolve_file_path(save, "../../etc/passwd", Path::new(""), true);
        assert!(p2.starts_with("/downloads"), "escaped: {}", p2.display());
    }

    #[test]
    fn interior_traversal_components_stripped_in_order() {
        // Interleaved Normal + ParentDir: only the Normal parts survive, in order.
        let p = resolve_file_path(Path::new("/downloads"), "Show", Path::new("foo/../../bar"), false);
        assert_eq!(p, PathBuf::from("/downloads/Show/foo/bar"));
    }

    #[test]
    fn unicode_name_preserved_and_traversal_stripped() {
        let p = resolve_file_path(Path::new("/downloads"), "日本語/../x", Path::new("f.bin"), false);
        assert!(p.starts_with("/downloads"), "escaped: {}", p.display());
        // Multibyte components survive as-is; the `..` is dropped.
        assert_eq!(p, PathBuf::from("/downloads/日本語/x/f.bin"));
    }

    #[test]
    fn info_hash_to_bytes_rejects_malformed_hashes() {
        use super::info_hash_to_bytes;

        // Non-hex characters in an otherwise 40-char string.
        assert!(info_hash_to_bytes(&"z".repeat(40)).is_none());
        // Empty input.
        assert!(info_hash_to_bytes("").is_none());
        // Wrong lengths on either side of 40 (odd lengths and 19/21 bytes).
        assert!(info_hash_to_bytes(&"a".repeat(38)).is_none());
        assert!(info_hash_to_bytes(&"a".repeat(42)).is_none());
        // A 32-char base32 info hash is not hex and must not decode.
        assert!(info_hash_to_bytes("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567").is_none());
    }

    #[test]
    fn info_hash_to_bytes_accepts_valid_hex() {
        use super::info_hash_to_bytes;

        let bytes = info_hash_to_bytes("1234567890abcdef1234567890abcdef12345678")
            .expect("valid 40-char hex hash decodes");
        assert_eq!(bytes.len(), 20);
        assert_eq!(&bytes[..4], &[0x12, 0x34, 0x56, 0x78]);
        // Uppercase is normalized and decodes identically.
        assert_eq!(
            info_hash_to_bytes("1234567890ABCDEF1234567890ABCDEF12345678"),
            Some(bytes)
        );
    }
}
