//! Download manager and BitTorrent protocol implementation

mod manager;
mod peer;
mod tracker;
mod protocol;
pub mod dht;
pub mod engine;
pub mod download_engine;

pub use manager::{DownloadManager, AddTorrentResult, ReconcileReport, ReconcileStatus};
pub(crate) use manager::normalize_info_hash;
pub use peer::Peer;
pub use tracker::TrackerClient;
pub use engine::{SeedingEngine, SeedEntry};
pub use dht::DhtNode;
pub use download_engine::{DownloadEngine, MetadataFetcher};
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

/// Build the on-disk path for a torrent file entry, sanitizing path
/// components to prevent absolute paths from bypassing the save directory.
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
    let safe: std::path::PathBuf = file_path
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .collect();
    if is_single || safe.as_os_str().is_empty() {
        save_path.join(if safe.as_os_str().is_empty() { std::path::Path::new(name) } else { &safe })
    } else {
        save_path.join(name).join(&safe)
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
