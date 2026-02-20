//! qBittorrent database import module
//! Parses qBittorrent's SQLite database and BT_backup folder

mod database;
mod fastresume;

pub use database::QBittorrentDatabase;
pub use fastresume::FastResumeParser;

use std::path::PathBuf;
use serde::{Deserialize, Serialize};

/// A torrent imported from qBittorrent
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QBTorrent {
    /// Info hash
    pub info_hash: String,
    /// Torrent name
    pub name: String,
    /// Save path
    pub save_path: PathBuf,
    /// Content path (actual location of files)
    pub content_path: Option<PathBuf>,
    /// Category
    pub category: Option<String>,
    /// Tags
    pub tags: Vec<String>,
    /// Added timestamp
    pub added_on: i64,
    /// Completed timestamp
    pub completed_on: Option<i64>,
    /// Total size
    pub total_size: u64,
    /// Downloaded amount
    pub downloaded: u64,
    /// Uploaded amount
    pub uploaded: u64,
    /// Ratio
    pub ratio: f64,
    /// Is seeding
    pub is_complete: bool,
    /// Path to .torrent file
    pub torrent_file_path: Option<PathBuf>,
    /// Priority settings for files
    pub file_priorities: Vec<u8>,
    /// Trackers
    pub trackers: Vec<String>,
}

/// Import result
#[derive(Debug)]
pub struct ImportResult {
    /// Successfully imported torrents
    pub torrents: Vec<QBTorrent>,
    /// Errors encountered
    pub errors: Vec<String>,
    /// Path that was imported from
    pub source_path: PathBuf,
}

impl ImportResult {
    pub fn new(source_path: PathBuf) -> Self {
        Self {
            torrents: Vec::new(),
            errors: Vec::new(),
            source_path,
        }
    }
    
    pub fn add_error(&mut self, error: impl Into<String>) {
        self.errors.push(error.into());
    }
}
