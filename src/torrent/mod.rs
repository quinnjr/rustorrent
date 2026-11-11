//! Core torrent management module
//! Handles parsing, metadata extraction, and torrent file operations

mod metadata;
pub mod parser;
pub mod piece;

pub use metadata::{FileInfo, FilePriority, TorrentMetadata};
pub use parser::TorrentParser;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Status of a torrent in the system
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TorrentStatus {
    /// Queued for download
    #[default]
    Queued,
    /// Currently downloading
    Downloading,
    /// Download paused
    Paused,
    /// Seeding (upload only)
    Seeding,
    /// Completed and stopped
    Completed,
    /// Error state
    Error,
    /// Checking files
    Checking,
    /// Files already exist, skipping download
    AlreadyComplete,
    /// Fetching metadata from peers (magnet link)
    FetchingMetadata,
}

impl std::fmt::Display for TorrentStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Queued => write!(f, "Queued"),
            Self::Downloading => write!(f, "Downloading"),
            Self::Paused => write!(f, "Paused"),
            Self::Seeding => write!(f, "Seeding"),
            Self::Completed => write!(f, "Completed"),
            Self::Error => write!(f, "Error"),
            Self::Checking => write!(f, "Checking"),
            Self::AlreadyComplete => write!(f, "Already Complete"),
            Self::FetchingMetadata => write!(f, "Fetching Metadata"),
        }
    }
}

/// A managed torrent in the application
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedTorrent {
    /// Unique identifier (info hash)
    pub info_hash: String,
    /// Display name
    pub name: String,
    /// Parsed metadata
    pub metadata: TorrentMetadata,
    /// Current status
    pub status: TorrentStatus,
    /// Download progress (0.0 - 1.0)
    pub progress: f64,
    /// Downloaded bytes
    pub downloaded: u64,
    /// Uploaded bytes
    pub uploaded: u64,
    /// Download speed (bytes/sec)
    pub download_speed: u64,
    /// Upload speed (bytes/sec)
    pub upload_speed: u64,
    /// Number of connected peers
    pub peers: usize,
    /// Number of connected seeds
    pub seeds: usize,
    /// Save path
    pub save_path: PathBuf,
    /// Source (e.g., "qBittorrent Import", "Added manually")
    pub source: String,
    /// Added timestamp
    pub added_at: DateTime<Utc>,
    /// Completed timestamp
    pub completed_at: Option<DateTime<Utc>>,
    /// Error message if in error state
    pub error_message: Option<String>,
    /// Original .torrent file path
    pub torrent_file: Option<PathBuf>,
    /// Tracker URLs
    pub trackers: Vec<String>,
    /// Category/label
    pub category: Option<String>,
    /// Tags
    pub tags: Vec<String>,
    /// Download pieces in order (sequential download).
    pub sequential: bool,
    /// Prioritize the first and last pieces (for streaming/previews).
    pub first_last_first: bool,
}

impl ManagedTorrent {
    /// Create a new managed torrent from metadata.
    ///
    /// `save_path` should already include any category subdirectory --
    /// callers are expected to resolve category paths via
    /// `AppConfig::effective_torrent_save_path` before calling this.
    pub fn new(metadata: TorrentMetadata, save_path: PathBuf, source: String) -> Self {
        Self {
            info_hash: metadata.info_hash.clone(),
            name: metadata.name.clone(),
            metadata,
            status: TorrentStatus::Queued,
            progress: 0.0,
            downloaded: 0,
            uploaded: 0,
            download_speed: 0,
            upload_speed: 0,
            peers: 0,
            seeds: 0,
            save_path,
            source,
            added_at: Utc::now(),
            completed_at: None,
            error_message: None,
            torrent_file: None,
            trackers: Vec::new(),
            category: None,
            tags: Vec::new(),
            sequential: false,
            first_last_first: false,
        }
    }

    /// Builder-style: attach a category to this torrent.
    pub fn with_category(mut self, category: Option<String>) -> Self {
        self.category = category;
        self
    }

    /// Change the torrent's category and save path together.
    ///
    /// `new_save_path` must already be the resolved category path
    /// (i.e. `AppConfig::effective_torrent_save_path` has been called).
    pub fn set_category(&mut self, category: Option<String>, new_save_path: PathBuf) {
        self.category = category;
        self.save_path = new_save_path;
    }

    /// Get the total size in bytes
    pub fn total_size(&self) -> u64 {
        self.metadata.total_size
    }

    /// Get remaining bytes to download
    pub fn remaining(&self) -> u64 {
        self.metadata.total_size.saturating_sub(self.downloaded)
    }

    /// Compute the share ratio (uploaded / downloaded).
    /// Returns 0.0 when nothing has been downloaded yet.
    pub fn ratio(&self) -> f64 {
        if self.downloaded == 0 {
            return 0.0;
        }
        self.uploaded as f64 / self.downloaded as f64
    }

    /// Estimate time remaining based on current speed
    pub fn eta(&self) -> Option<std::time::Duration> {
        if self.download_speed == 0 {
            return None;
        }
        let remaining = self.remaining();
        Some(std::time::Duration::from_secs(
            remaining / self.download_speed,
        ))
    }

    /// Set error state with message
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.status = TorrentStatus::Error;
        self.error_message = Some(message.into());
    }

    /// Mark as completed
    pub fn mark_completed(&mut self) {
        self.status = TorrentStatus::Completed;
        self.progress = 1.0;
        self.downloaded = self.metadata.total_size;
        self.completed_at = Some(Utc::now());
    }

    /// Mark as completed with selective file downloading.
    ///
    /// `selected_bytes` is the total size of pieces needed by non-skipped
    /// files — the actual amount downloaded when not all files are selected.
    pub fn mark_completed_selective(&mut self, selected_bytes: u64) {
        self.status = TorrentStatus::Completed;
        self.progress = 1.0;
        self.downloaded = selected_bytes;
        self.completed_at = Some(Utc::now());
    }

    /// Mark as already complete (files exist)
    pub fn mark_already_complete(&mut self) {
        self.status = TorrentStatus::AlreadyComplete;
        self.progress = 1.0;
        self.downloaded = self.metadata.total_size;
        self.completed_at = Some(Utc::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_torrent(total_size: u64) -> ManagedTorrent {
        let metadata = TorrentMetadata {
            info_hash: "1234567890abcdef1234567890abcdef12345678".to_string(),
            name: "Test".to_string(),
            total_size,
            piece_length: 16384,
            num_pieces: 0,
            piece_hashes: Arc::new(Vec::new()),
            files: Vec::new(),
            is_single_file: true,
            announce: None,
            announce_list: Vec::new(),
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        };
        ManagedTorrent::new(metadata, PathBuf::from("/downloads"), "test".to_string())
    }

    #[test]
    fn eta_is_none_at_zero_speed() {
        let mut t = test_torrent(1000);
        t.download_speed = 0;
        // Must not divide by zero.
        assert_eq!(t.eta(), None);
    }

    #[test]
    fn eta_uses_remaining_over_speed() {
        let mut t = test_torrent(1000);
        t.downloaded = 200;
        t.download_speed = 100;
        assert_eq!(t.eta(), Some(std::time::Duration::from_secs(8)));
    }

    #[test]
    fn ratio_is_zero_when_nothing_downloaded() {
        let mut t = test_torrent(1000);
        t.downloaded = 0;
        t.uploaded = 500;
        // Must be 0.0, not infinity/NaN.
        let r = t.ratio();
        assert!(r.is_finite(), "ratio must not be infinite");
        assert_eq!(r, 0.0);
    }

    #[test]
    fn ratio_divides_uploaded_by_downloaded() {
        let mut t = test_torrent(1000);
        t.downloaded = 1000;
        t.uploaded = 500;
        assert_eq!(t.ratio(), 0.5);
    }
}
