//! qBittorrent SQLite database parser

use std::path::{Path, PathBuf};
use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use walkdir::WalkDir;

use super::{QBTorrent, ImportResult, FastResumeParser};

/// qBittorrent database handler
pub struct QBittorrentDatabase {
    /// Path to qBittorrent config directory
    config_path: PathBuf,
}

impl QBittorrentDatabase {
    /// Create new database handler with config path
    pub fn new(config_path: impl Into<PathBuf>) -> Self {
        Self {
            config_path: config_path.into(),
        }
    }
    
    /// Find default qBittorrent config path for the current platform
    pub fn default_config_path() -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            let home = std::env::var("HOME").ok()?;
            let path = PathBuf::from(home).join(".local/share/qBittorrent");
            if path.exists() {
                return Some(path);
            }
            // Also check XDG_DATA_HOME
            if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
                let path = PathBuf::from(data_home).join("qBittorrent");
                if path.exists() {
                    return Some(path);
                }
            }
        }
        
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME").ok()?;
            let path = PathBuf::from(home).join("Library/Application Support/qBittorrent");
            if path.exists() {
                return Some(path);
            }
        }
        
        #[cfg(target_os = "windows")]
        {
            if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                let path = PathBuf::from(local_app_data).join("qBittorrent");
                if path.exists() {
                    return Some(path);
                }
            }
        }
        
        None
    }
    
    /// Get path to BT_backup folder
    pub fn bt_backup_path(&self) -> PathBuf {
        self.config_path.join("BT_backup")
    }
    
    /// Import all torrents from qBittorrent
    pub fn import_all(&self) -> Result<ImportResult> {
        let mut result = ImportResult::new(self.config_path.clone());
        
        let bt_backup = self.bt_backup_path();
        if !bt_backup.exists() {
            bail!("BT_backup directory not found: {}", bt_backup.display());
        }
        
        // Find all .fastresume files
        for entry in WalkDir::new(&bt_backup)
            .max_depth(1)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.extension().map_or(false, |e| e == "fastresume") {
                match self.parse_fastresume(path) {
                    Ok(torrent) => result.torrents.push(torrent),
                    Err(e) => result.add_error(format!(
                        "Failed to parse {}: {}", 
                        path.display(), 
                        e
                    )),
                }
            }
        }
        
        // Also try to read from SQLite database if it exists
        let db_path = self.config_path.join("torrents.db");
        if db_path.exists() {
            if let Err(e) = self.import_from_sqlite(&db_path, &mut result) {
                result.add_error(format!("SQLite import error: {}", e));
            }
        }
        
        Ok(result)
    }
    
    /// Parse a single .fastresume file
    fn parse_fastresume(&self, path: &Path) -> Result<QBTorrent> {
        FastResumeParser::parse(path)
    }
    
    /// Import from SQLite database (qBittorrent 4.4+)
    fn import_from_sqlite(&self, db_path: &Path, result: &mut ImportResult) -> Result<()> {
        let conn = Connection::open(db_path)
            .context("Failed to open qBittorrent database")?;
        
        // Query torrents table
        let mut stmt = conn.prepare(
            "SELECT id, name, category, save_path FROM torrents"
        )?;
        
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,  // info hash
                row.get::<_, String>(1)?,  // name
                row.get::<_, Option<String>>(2)?, // category
                row.get::<_, String>(3)?,  // save path
            ))
        })?;
        
        for row in rows {
            if let Ok((hash, name, category, save_path)) = row {
                // Check if we already have this torrent from fastresume
                if !result.torrents.iter().any(|t| t.info_hash == hash) {
                    result.torrents.push(QBTorrent {
                        info_hash: hash,
                        name,
                        save_path: PathBuf::from(save_path),
                        content_path: None,
                        category,
                        tags: Vec::new(),
                        added_on: 0,
                        completed_on: None,
                        total_size: 0,
                        downloaded: 0,
                        uploaded: 0,
                        ratio: 0.0,
                        is_complete: false,
                        torrent_file_path: None,
                        file_priorities: Vec::new(),
                        trackers: Vec::new(),
                    });
                }
            }
        }
        
        Ok(())
    }
    
    /// Find .torrent file for an info hash
    pub fn find_torrent_file(&self, info_hash: &str) -> Option<PathBuf> {
        let bt_backup = self.bt_backup_path();
        let torrent_path = bt_backup.join(format!("{}.torrent", info_hash));
        
        if torrent_path.exists() {
            Some(torrent_path)
        } else {
            // Also check lowercase
            let torrent_path = bt_backup.join(format!("{}.torrent", info_hash.to_lowercase()));
            if torrent_path.exists() {
                Some(torrent_path)
            } else {
                None
            }
        }
    }
}
